//! Transcript and result files. A transcript line counts only once `jobs.events_committed` covers it.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::Serialize;
use serde_json::Value;

use super::{Database, Row, StoreError};
use crate::models::JobState;

const MAX_CURSORS_PER_JOB: usize = 8;
const LOCK_STRIPES: usize = 16;
const TAIL_CHUNK: u64 = 8192;
const MAX_TAIL_SKIP: i64 = 64;

/// The count of committed lines and the byte offset just after the last one.
type Offset = (i64, u64);
type Lines = Vec<(i64, Vec<u8>)>;

struct Inner {
    streams_dir: PathBuf,
    results_dir: PathBuf,
    /// Striped locks that an append holds for its whole write.
    appends: [Mutex<()>; LOCK_STRIPES],
    /// The offsets of the jobs of each stripe. Held only for one lookup or update, so a tail never waits on an append.
    offsets: [Mutex<HashMap<String, Offset>>; LOCK_STRIPES],
    /// job_id -> (seq, byte offset just after line seq), oldest first. A reader at cursor `seq` seeks instead of scanning.
    /// Guarded by its own lock so reads never wait on an append. `epoch` counts drops.
    cursors: Mutex<HashMap<String, Vec<(i64, u64)>>>,
    epoch: AtomicU64,
}

/// Append JSON lines to `streams/<job_id>.jsonl`, then commit the count. Readers stop at the count.
#[derive(Clone)]
pub struct Transcripts {
    inner: Arc<Inner>,
}

/// The formatter of Python `json.dumps(..., ensure_ascii=False)`: `", "` and `": "` separators.
struct PythonFormatter;

impl serde_json::ser::Formatter for PythonFormatter {
    fn begin_array_value<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(b", ")
        }
    }

    fn begin_object_key<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(b", ")
        }
    }

    fn begin_object_value<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        writer.write_all(b": ")
    }
}

fn dumps(event: &Value) -> Result<Vec<u8>, StoreError> {
    let mut serializer = serde_json::Serializer::with_formatter(Vec::new(), PythonFormatter);
    event
        .serialize(&mut serializer)
        .map_err(|error| StoreError::Invalid(error.to_string()))?;
    Ok(serializer.into_inner())
}

/// The work that the tail reads of this thread have done, so a test can check that the offset cache bounds it.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct ReadStats {
    /// Scans of a file from line 1 by `tail`.
    scans: usize,
    /// Scans of a file from line 1 by `append`, to find where the committed lines end.
    offset_scans: usize,
    tail_bytes: usize,
    parsed: usize,
}

#[cfg(test)]
thread_local! {
    static READ_STATS: std::cell::Cell<ReadStats> = std::cell::Cell::default();
}

#[cfg(test)]
fn record(update: impl FnOnce(&mut ReadStats)) {
    let mut stats = READ_STATS.get();
    update(&mut stats);
    READ_STATS.set(stats);
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Make a directory with mode 0700 where the platform has modes. An existing directory is fine.
fn make_dir(path: &Path) -> io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        other => other,
    }
}

fn private_options() -> OpenOptions {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// `json.loads` of one line, as a row with its `seq`. A line that is not a JSON object becomes an `invalid` event.
fn parse_line(line: &[u8], seq: i64) -> Row {
    #[cfg(test)]
    record(|stats| stats.parsed += 1);
    let text = String::from_utf8_lossy(line);
    let mut payload = match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => map,
        _ => {
            let mut map = Row::new();
            map.insert("kind".to_owned(), Value::from("invalid"));
            map.insert("data".to_owned(), Value::Object(Row::new()));
            map
        }
    };
    payload.insert("seq".to_owned(), Value::from(seq));
    payload
}

fn read_line(reader: &mut BufReader<File>) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    reader.read_until(b'\n', &mut line)?;
    Ok(line)
}

impl Transcripts {
    pub fn new(streams_dir: impl Into<PathBuf>, results_dir: impl Into<PathBuf>) -> Transcripts {
        Transcripts {
            inner: Arc::new(Inner {
                streams_dir: streams_dir.into(),
                results_dir: results_dir.into(),
                appends: std::array::from_fn(|_| Mutex::new(())),
                offsets: std::array::from_fn(|_| Mutex::new(HashMap::new())),
                cursors: Mutex::new(HashMap::new()),
                epoch: AtomicU64::new(0),
            }),
        }
    }

    /// The transcripts beside a database file.
    pub fn for_database(db: &Database) -> Transcripts {
        Transcripts::new(db.streams_dir(), db.results_dir())
    }

    pub fn stream_path(&self, job_id: &str) -> PathBuf {
        self.inner.streams_dir.join(format!("{job_id}.jsonl"))
    }

    pub fn result_path(&self, job_id: &str) -> PathBuf {
        self.inner.results_dir.join(format!("{job_id}.md"))
    }

    /// The stripe of a job: FNV-1a of the ID, modulo the stripe count.
    fn stripe(job_id: &str) -> usize {
        let hash = job_id.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
        (hash % LOCK_STRIPES as u64) as usize
    }

    /// Write the events as lines after the committed ones, then raise `events_committed` in the transaction.
    ///
    /// Lines left by a crash between the write and the commit are overwritten.
    pub async fn append(
        &self,
        db: &Database,
        job_id: &str,
        events: Vec<Value>,
    ) -> Result<(), StoreError> {
        if events.is_empty() {
            return Ok(());
        }
        let (this, job_id) = (self.clone(), job_id.to_owned());
        super::write(db, move |conn| this.append_in(conn, &job_id, &events)).await
    }

    /// `append` inside the transaction of the caller.
    pub fn append_in(
        &self,
        conn: &Transaction,
        job_id: &str,
        events: &[Value],
    ) -> Result<(), StoreError> {
        if events.is_empty() {
            return Ok(());
        }
        let mut payload = Vec::new();
        for event in events {
            payload.extend(dumps(event)?);
            payload.push(b'\n');
        }
        make_dir(&self.inner.streams_dir)?;
        let path = self.stream_path(job_id);
        let stripe = Self::stripe(job_id);
        let _append = lock(&self.inner.appends[stripe]);
        let committed: i64 = conn
            .query_row(
                "SELECT events_committed FROM jobs WHERE id=?1",
                [job_id],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let cached = lock(&self.inner.offsets[stripe]).get(job_id).copied();
        let offset = match cached {
            Some((count, offset)) if count == committed => offset,
            _ => committed_offset(&path, committed),
        };
        let mut handle = private_options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        handle.seek(SeekFrom::Start(offset))?;
        handle.set_len(offset)?;
        handle.write_all(&payload)?;
        drop(handle);
        conn.execute(
            "UPDATE jobs SET events_committed=events_committed+?1 WHERE id=?2",
            rusqlite::params![events.len() as i64, job_id],
        )?;
        lock(&self.inner.offsets[stripe]).insert(
            job_id.to_owned(),
            (
                committed + events.len() as i64,
                offset + payload.len() as u64,
            ),
        );
        Ok(())
    }

    /// Up to `limit` events after line `after`, the last seq returned, and whether more are committed.
    pub async fn read(
        &self,
        db: &Database,
        job_id: &str,
        after: i64,
        limit: i64,
    ) -> Result<(Vec<Row>, i64, bool), StoreError> {
        let (this, job_id) = (self.clone(), job_id.to_owned());
        super::read(db, move |conn| this.read_in(conn, &job_id, after, limit)).await
    }

    /// `read` on the connection of the caller.
    pub fn read_in(
        &self,
        conn: &Connection,
        job_id: &str,
        after: i64,
        limit: i64,
    ) -> Result<(Vec<Row>, i64, bool), StoreError> {
        // Taken before the state read: a drop after this point makes `remember` skip, so a job that turns
        // terminal during the read leaves no cursors behind.
        let epoch = self.inner.epoch.load(Ordering::SeqCst);
        let row: Option<(i64, String)> = conn
            .query_row(
                "SELECT events_committed, state FROM jobs WHERE id=?1",
                [job_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let committed = row.as_ref().map_or(0, |(committed, _)| *committed);
        // A finished job's transcript is no longer paged live, so its cursors are not kept.
        let cache = row.as_ref().is_some_and(|(_, state)| {
            state
                .parse::<JobState>()
                .map_or(true, |state| !state.is_terminal())
        });
        let mut events: Vec<Row> = Vec::new();
        let mut last = after;
        let Ok(file) = File::open(self.stream_path(job_id)) else {
            return Ok((events, last, false));
        };
        let mut reader = BufReader::new(file);
        let start = if after >= committed {
            None
        } else {
            self.seek(&mut reader, job_id, after, cache, epoch)?
        };
        let Some(mut offset) = start else {
            return Ok((events, last, false));
        };
        for seq in after + 1..=committed {
            let line = read_line(&mut reader)?;
            if line.is_empty() {
                break;
            }
            if events.len() as i64 >= limit {
                if cache && last > after {
                    self.remember(job_id, last, offset, epoch);
                }
                return Ok((events, last, true));
            }
            offset += line.len() as u64;
            events.push(parse_line(&line, seq));
            last = seq;
        }
        if cache && last > after {
            self.remember(job_id, last, offset, epoch);
        }
        Ok((events, last, false))
    }

    /// Up to the last `limit` committed events of `job_id`, oldest first.
    pub async fn tail(
        &self,
        db: &Database,
        job_id: &str,
        limit: i64,
        committed: Option<i64>,
    ) -> Result<Vec<Row>, StoreError> {
        let (this, job_id) = (self.clone(), job_id.to_owned());
        super::read(db, move |conn| {
            this.tail_in(conn, &job_id, limit, committed)
        })
        .await
    }

    /// `tail` on the connection of the caller.
    pub fn tail_in(
        &self,
        conn: &Connection,
        job_id: &str,
        limit: i64,
        committed: Option<i64>,
    ) -> Result<Vec<Row>, StoreError> {
        if limit <= 0 {
            return Ok(Vec::new());
        }
        let committed = match committed {
            Some(committed) => committed,
            None => conn
                .query_row(
                    "SELECT events_committed FROM jobs WHERE id=?1",
                    [job_id],
                    |row| row.get(0),
                )
                .optional()?
                .unwrap_or(0),
        };
        if committed <= 0 {
            return Ok(Vec::new());
        }
        let cached = lock(&self.inner.offsets[Self::stripe(job_id)])
            .get(job_id)
            .copied();
        let scanned = (|| -> io::Result<(Lines, Option<u64>)> {
            let mut handle = File::open(self.stream_path(job_id))?;
            let from_offset = match cached {
                Some((count, end_offset)) => {
                    tail_from_offset(&mut handle, end_offset, count, committed, limit)?
                }
                None => None,
            };
            match from_offset {
                Some(lines) => Ok((lines, None)),
                None => tail_scan(handle, committed, limit),
            }
        })();
        let Ok((raw, end_offset)) = scanned else {
            return Ok(Vec::new());
        };
        if let Some(end_offset) = end_offset {
            self.remember_offset(job_id, committed, end_offset);
        }
        Ok(raw
            .iter()
            .map(|(seq, line)| parse_line(line, *seq))
            .collect())
    }

    fn remember_offset(&self, job_id: &str, committed: i64, end_offset: u64) {
        let mut offsets = lock(&self.inner.offsets[Self::stripe(job_id)]);
        if offsets
            .get(job_id)
            .is_none_or(|existing| existing.0 < committed)
        {
            offsets.insert(job_id.to_owned(), (committed, end_offset));
        }
    }

    /// Position `reader` at the start of line `after + 1` and return its offset. None when the file has fewer lines.
    fn seek(
        &self,
        reader: &mut BufReader<File>,
        job_id: &str,
        after: i64,
        cache: bool,
        epoch: u64,
    ) -> Result<Option<u64>, StoreError> {
        if after == 0 {
            return Ok(Some(0));
        }
        let cached = lock(&self.inner.cursors).get(job_id).and_then(|cursors| {
            cursors
                .iter()
                .find(|(seq, _)| *seq == after)
                .map(|(_, offset)| *offset)
        });
        if let Some(offset) = cached {
            // A line start follows a newline. Anything else means the file was replaced under the cache.
            reader.seek(SeekFrom::Start(offset.saturating_sub(1)))?;
            let mut byte = [0u8; 1];
            if reader.read(&mut byte)? == 1 && byte[0] == b'\n' {
                return Ok(Some(offset));
            }
            lock(&self.inner.cursors).remove(job_id);
            reader.seek(SeekFrom::Start(0))?;
        }
        let mut offset = 0u64;
        for _ in 0..after {
            let line = read_line(reader)?;
            if line.is_empty() {
                return Ok(None);
            }
            offset += line.len() as u64;
        }
        if cache {
            self.remember(job_id, after, offset, epoch);
        }
        Ok(Some(offset))
    }

    fn remember(&self, job_id: &str, seq: i64, offset: u64, epoch: u64) {
        let mut cursors = lock(&self.inner.cursors);
        if epoch != self.inner.epoch.load(Ordering::SeqCst) {
            return;
        }
        let list = cursors.entry(job_id.to_owned()).or_default();
        list.retain(|(existing, _)| *existing != seq);
        list.push((seq, offset));
        while list.len() > MAX_CURSORS_PER_JOB {
            list.remove(0);
        }
    }

    fn drop_cursors(&self, job_id: &str) {
        let mut cursors = lock(&self.inner.cursors);
        self.inner.epoch.fetch_add(1, Ordering::SeqCst);
        cursors.remove(job_id);
    }

    /// Write the result, which happens once when the job turns terminal. Drop its read cursors.
    pub fn write_result(&self, job_id: &str, text: &str) -> io::Result<()> {
        self.drop_cursors(job_id);
        make_dir(&self.inner.results_dir)?;
        let mut handle = private_options()
            .write(true)
            .create(true)
            .truncate(true)
            .open(self.result_path(job_id))?;
        handle.write_all(text.as_bytes())
    }

    /// Delete the stream and the result of a job. A missing file counts as removed.
    pub fn remove(&self, job_id: &str) -> io::Result<()> {
        remove_if_present(&self.stream_path(job_id))?;
        remove_if_present(&self.result_path(job_id))?;
        let stripe = Self::stripe(job_id);
        {
            let _append = lock(&self.inner.appends[stripe]);
            lock(&self.inner.offsets[stripe]).remove(job_id);
        }
        self.drop_cursors(job_id);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn cursor_seqs(&self, job_id: &str) -> Vec<i64> {
        let cursors = lock(&self.inner.cursors);
        let mut seqs: Vec<i64> = cursors
            .get(job_id)
            .map(|list| list.iter().map(|(seq, _)| *seq).collect())
            .unwrap_or_default();
        seqs.sort_unstable();
        seqs
    }

    #[cfg(test)]
    pub(crate) fn has_offset(&self, job_id: &str) -> bool {
        lock(&self.inner.offsets[Self::stripe(job_id)]).contains_key(job_id)
    }

    #[cfg(test)]
    pub(crate) fn epoch(&self) -> u64 {
        self.inner.epoch.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn remember_for_test(&self, job_id: &str, seq: i64, offset: u64, epoch: u64) {
        self.remember(job_id, seq, offset, epoch);
    }
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// The byte offset after the first `committed` lines of the file; 0 when it does not exist.
fn committed_offset(path: &Path, committed: i64) -> u64 {
    #[cfg(test)]
    record(|stats| stats.offset_scans += 1);
    let Ok(file) = File::open(path) else {
        return 0;
    };
    let mut reader = BufReader::new(file);
    let mut offset = 0u64;
    for _ in 0..committed {
        match read_line(&mut reader) {
            Ok(line) if !line.is_empty() => offset += line.len() as u64,
            _ => break,
        }
    }
    offset
}

/// Read the last lines from the cached end offset. None when the cache cannot be trusted.
fn tail_from_offset(
    handle: &mut File,
    end_offset: u64,
    cached_count: i64,
    committed: i64,
    limit: i64,
) -> io::Result<Option<Lines>> {
    if end_offset == 0 {
        return Ok(None);
    }
    let skip = cached_count - committed;
    if !(0..=MAX_TAIL_SKIP).contains(&skip) {
        return Ok(None);
    }
    let length = handle.seek(SeekFrom::End(0))?;
    if end_offset > length {
        return Ok(None);
    }
    handle.seek(SeekFrom::Start(end_offset - 1))?;
    let mut byte = [0u8; 1];
    #[cfg(test)]
    record(|stats| stats.tail_bytes += 1);
    if handle.read(&mut byte)? != 1 || byte[0] != b'\n' {
        return Ok(None);
    }
    let need = (limit.min(committed) + skip) as usize;
    let mut pos = end_offset;
    let mut newlines = 0usize;
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    while pos > 0 && newlines <= need {
        let step = TAIL_CHUNK.min(pos);
        pos -= step;
        handle.seek(SeekFrom::Start(pos))?;
        let mut chunk = vec![0u8; step as usize];
        let mut filled = 0;
        while filled < chunk.len() {
            let read = handle.read(&mut chunk[filled..])?;
            if read == 0 {
                break;
            }
            filled += read;
        }
        if filled != chunk.len() {
            return Ok(None);
        }
        #[cfg(test)]
        record(|stats| stats.tail_bytes += filled);
        newlines += chunk.iter().filter(|byte| **byte == b'\n').count();
        chunks.push(chunk);
    }
    let buffer: Vec<u8> = chunks.into_iter().rev().flatten().collect();
    if !buffer.ends_with(b"\n") {
        return Ok(None);
    }
    let lines: Vec<&[u8]> = buffer[..buffer.len() - 1]
        .split(|byte| *byte == b'\n')
        .collect();
    if pos == 0 {
        if lines.len() as i64 != cached_count {
            return Ok(None);
        }
    } else if lines.len() <= need {
        return Ok(None);
    }
    let window = &lines[lines.len().saturating_sub(need)..];
    let selected = &window[..window.len().saturating_sub(skip as usize)];
    let first_seq = committed - selected.len() as i64 + 1;
    Ok(Some(
        selected
            .iter()
            .enumerate()
            .map(|(index, line)| (first_seq + index as i64, [*line, b"\n"].concat()))
            .collect(),
    ))
}

/// Scan the file from line 1. Returns the last `limit` lines and the end offset when all committed lines are complete.
fn tail_scan(mut handle: File, committed: i64, limit: i64) -> io::Result<(Lines, Option<u64>)> {
    #[cfg(test)]
    record(|stats| stats.scans += 1);
    handle.seek(SeekFrom::Start(0))?;
    let mut reader = BufReader::new(handle);
    let mut ring: std::collections::VecDeque<(i64, Vec<u8>)> = std::collections::VecDeque::new();
    let mut read_lines = 0;
    let mut offset = 0u64;
    let mut last_line: Vec<u8> = Vec::new();
    for seq in 1..=committed {
        let line = read_line(&mut reader)?;
        if line.is_empty() {
            break;
        }
        #[cfg(test)]
        record(|stats| stats.tail_bytes += line.len());
        read_lines = seq;
        offset += line.len() as u64;
        last_line.clone_from(&line);
        if ring.len() as i64 == limit {
            ring.pop_front();
        }
        ring.push_back((seq, line));
    }
    let end_offset = (read_lines == committed && last_line.ends_with(b"\n")).then_some(offset);
    Ok((ring.into_iter().collect(), end_offset))
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use serde_json::json;

    use super::super::jobs::{self, FinishJob};
    use super::super::testing::{add_job, db_with_project};
    use super::*;

    const LIMIT_WAIT: Duration = Duration::from_secs(5);

    /// A database with the project `p`, a running job, and the transcripts beside the file.
    async fn setup(dir: &tempfile::TempDir, job_ids: &[&str]) -> (Database, Transcripts) {
        let db = db_with_project(dir).await;
        for job_id in job_ids {
            add_job(&db, job_id).await;
            jobs::start(&db, job_id).await.unwrap();
        }
        let store = Transcripts::for_database(&db);
        (db, store)
    }

    fn text_events(count: usize) -> Vec<Value> {
        (1..=count)
            .map(|index| json!({"kind": "text", "data": {"text": format!("é{index}")}}))
            .collect()
    }

    async fn transcript(dir: &tempfile::TempDir, count: usize) -> (Database, Transcripts) {
        let (db, store) = setup(dir, &["j"]).await;
        store.append(&db, "j", text_events(count)).await.unwrap();
        (db, store)
    }

    fn seqs(events: &[Row]) -> Vec<i64> {
        events
            .iter()
            .map(|event| event["seq"].as_i64().unwrap())
            .collect()
    }

    fn committed_of(row: &Row) -> i64 {
        row["events_committed"].as_i64().unwrap()
    }

    /// The pre-cursor reader: scan from line 1 and map each line.
    fn line_scan(path: &Path, committed: i64, after: i64, limit: i64) -> (Vec<Row>, i64, bool) {
        let bytes = fs::read(path).unwrap();
        let mut events = Vec::new();
        let mut last = after;
        for (index, line) in bytes.split_inclusive(|byte| *byte == b'\n').enumerate() {
            let seq = index as i64 + 1;
            if seq > committed {
                break;
            }
            if seq <= after {
                continue;
            }
            if events.len() as i64 >= limit {
                return (events, last, true);
            }
            events.push(parse_line(line, seq));
            last = seq;
        }
        (events, last, false)
    }

    /// Two job IDs in distinct stripes.
    fn distinct_stripe_pair() -> (String, String) {
        let first = "job-a".to_owned();
        let stripe = Transcripts::stripe(&first);
        let second = (0..100)
            .map(|index| format!("job-b-{index}"))
            .find(|candidate| Transcripts::stripe(candidate) != stripe)
            .expect("two job IDs in distinct stripes");
        (first, second)
    }

    /// Hold the append lock of the stripe of `job_id` on another thread until the returned sender fires or drops.
    fn hold_stripe(
        store: &Transcripts,
        job_id: &str,
    ) -> (mpsc::Sender<()>, thread::JoinHandle<()>) {
        let (release, wait) = mpsc::channel::<()>();
        let (held, held_rx) = mpsc::channel::<()>();
        let (store, stripe) = (store.clone(), Transcripts::stripe(job_id));
        let handle = thread::spawn(move || {
            let _guard = lock(&store.inner.appends[stripe]);
            held.send(()).unwrap();
            let _ = wait.recv_timeout(Duration::from_secs(30));
        });
        held_rx.recv_timeout(LIMIT_WAIT).unwrap();
        (release, handle)
    }

    #[test]
    fn transcripts_use_16_striped_locks_keyed_by_the_job_id() {
        let dir = tempfile::tempdir().unwrap();
        let store = Transcripts::new(dir.path().join("streams"), dir.path().join("results"));
        assert_eq!(store.inner.appends.len(), 16);
        let (job_a, job_b) = distinct_stripe_pair();
        assert_ne!(Transcripts::stripe(&job_a), Transcripts::stripe(&job_b));
        assert_eq!(Transcripts::stripe(&job_a), Transcripts::stripe(&job_a));
        let stripes: std::collections::HashSet<usize> = (0..200)
            .map(|index| Transcripts::stripe(&format!("job-{index}")))
            .collect();
        assert!(stripes.iter().all(|stripe| *stripe < 16));
        assert!(stripes.len() > 8, "{stripes:?}");
    }

    #[tokio::test]
    async fn an_append_to_another_stripe_does_not_wait_for_a_held_stripe() {
        let dir = tempfile::tempdir().unwrap();
        let (job_a, job_b) = distinct_stripe_pair();
        let (db, store) = setup(&dir, &[&job_a, &job_b]).await;
        let (release, holder) = hold_stripe(&store, &job_a);
        let append = store.append(&db, &job_b, vec![json!({"job": job_b, "n": 0})]);
        tokio::time::timeout(LIMIT_WAIT, append)
            .await
            .expect("the other stripe stays free")
            .unwrap();
        let (events, last, more) = store.read(&db, &job_b, 0, 10).await.unwrap();
        assert_eq!((events.len(), last, more), (1, 1, false));
        assert_eq!(events[0]["job"], json!(job_b));
        release.send(()).unwrap();
        holder.join().unwrap();
        let blocked = store.append(&db, &job_a, vec![json!({"job": job_a, "n": 0})]);
        tokio::time::timeout(LIMIT_WAIT, blocked)
            .await
            .expect("the stripe is free again")
            .unwrap();
    }

    #[tokio::test]
    async fn an_append_to_a_held_stripe_waits_until_the_holder_releases_it() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = setup(&dir, &["j"]).await;
        let (release, holder) = hold_stripe(&store, "j");
        let append = store.append(&db, "j", vec![json!({"n": 0})]);
        tokio::pin!(append);
        assert!(
            tokio::time::timeout(Duration::from_millis(300), &mut append)
                .await
                .is_err()
        );
        assert_eq!(store.read(&db, "j", 0, 10).await.unwrap().1, 0);
        release.send(()).unwrap();
        holder.join().unwrap();
        append.await.unwrap();
        assert_eq!(
            committed_of(&jobs::record(&db, "j").await.unwrap().unwrap()),
            1
        );
        assert_eq!(store.read(&db, "j", 0, 10).await.unwrap().1, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_appends_to_two_jobs_stay_correct() {
        let dir = tempfile::tempdir().unwrap();
        let (job_a, job_b) = distinct_stripe_pair();
        let (db, store) = setup(&dir, &[&job_a, &job_b]).await;
        let (db, store) = (Arc::new(db), Arc::new(store));
        let mut tasks = Vec::new();
        for job_id in [job_a.clone(), job_b.clone()] {
            let (db, store) = (Arc::clone(&db), Arc::clone(&store));
            tasks.push(tokio::spawn(async move {
                for n in 0..50 {
                    store
                        .append(&db, &job_id, vec![json!({"job": job_id, "n": n})])
                        .await
                        .unwrap();
                }
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        for job_id in [&job_a, &job_b] {
            let record = jobs::record(&db, job_id).await.unwrap().unwrap();
            assert_eq!(committed_of(&record), 50);
            let (events, last, more) = store.read(&db, job_id, 0, 100).await.unwrap();
            assert_eq!((last, more), (50, false));
            let got: Vec<(i64, String, i64)> = events
                .iter()
                .map(|event| {
                    (
                        event["seq"].as_i64().unwrap(),
                        event["job"].as_str().unwrap().to_owned(),
                        event["n"].as_i64().unwrap(),
                    )
                })
                .collect();
            let want: Vec<(i64, String, i64)> =
                (0..50).map(|n| (n + 1, job_id.clone(), n)).collect();
            assert_eq!(got, want);
            let raw = fs::read_to_string(store.stream_path(job_id)).unwrap();
            let numbers: Vec<i64> = raw
                .lines()
                .map(|line| {
                    serde_json::from_str::<Value>(line).unwrap()["n"]
                        .as_i64()
                        .unwrap()
                })
                .collect();
            assert_eq!(numbers, (0..50).collect::<Vec<i64>>());
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_appends_to_one_job_and_remove_stay_safe() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = setup(&dir, &["shared-job"]).await;
        let (db, store) = (Arc::new(db), Arc::new(store));
        let mut tasks = Vec::new();
        for tag in ["t1", "t2"] {
            let (db, store) = (Arc::clone(&db), Arc::clone(&store));
            tasks.push(tokio::spawn(async move {
                for n in 0..40 {
                    store
                        .append(&db, "shared-job", vec![json!({"tag": tag, "n": n})])
                        .await
                        .unwrap();
                }
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        let record = jobs::record(&db, "shared-job").await.unwrap().unwrap();
        assert_eq!(committed_of(&record), 80);
        let (events, last, more) = store.read(&db, "shared-job", 0, 100).await.unwrap();
        assert_eq!((last, more), (80, false));
        let seen: std::collections::HashSet<(String, i64)> = events
            .iter()
            .map(|event| {
                (
                    event["tag"].as_str().unwrap().to_owned(),
                    event["n"].as_i64().unwrap(),
                )
            })
            .collect();
        let expected: std::collections::HashSet<(String, i64)> = ["t1", "t2"]
            .iter()
            .flat_map(|tag| (0..40).map(move |n| ((*tag).to_owned(), n)))
            .collect();
        assert_eq!(seen, expected);
        assert!(store.has_offset("shared-job"));
        store.remove("shared-job").unwrap();
        assert!(!store.stream_path("shared-job").exists());
        assert!(!store.has_offset("shared-job"));
    }

    #[tokio::test]
    async fn stream_events_append_to_one_private_jsonl_file_in_the_python_json_form() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = setup(&dir, &["j"]).await;
        store
            .append(
                &db,
                "j",
                vec![
                    json!({"kind": "text", "data": {"text": "é"}}),
                    json!({"kind": "text", "data": {"text": "b"}}),
                ],
            )
            .await
            .unwrap();
        store
            .append(
                &db,
                "j",
                vec![json!({"kind": "tool", "data": {"name": "c", "ids": [1, 2]}})],
            )
            .await
            .unwrap();
        store.append(&db, "j", Vec::new()).await.unwrap();
        let path = store.stream_path("j");
        assert_eq!(path, dir.path().join("streams").join("j.jsonl"));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "{\"kind\": \"text\", \"data\": {\"text\": \"é\"}}\n\
             {\"kind\": \"text\", \"data\": {\"text\": \"b\"}}\n\
             {\"kind\": \"tool\", \"data\": {\"name\": \"c\", \"ids\": [1, 2]}}\n"
        );
        assert_eq!(
            committed_of(&jobs::record(&db, "j").await.unwrap().unwrap()),
            3
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(&dir.path().join("streams")), 0o700);
        }
    }

    #[tokio::test]
    async fn an_append_overwrites_lines_that_a_crash_left_after_the_committed_count() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = transcript(&dir, 2).await;
        let mut handle = OpenOptions::new()
            .append(true)
            .open(store.stream_path("j"))
            .unwrap();
        handle
            .write_all(b"{\"kind\": \"text\", \"data\": {\"text\": \"lost\"}}\n{\"kind\": \"te")
            .unwrap();
        drop(handle);
        // A new object has no offset cache, like a restarted daemon.
        let restarted = Transcripts::for_database(&db);
        restarted
            .append(
                &db,
                "j",
                vec![json!({"kind": "text", "data": {"text": "kept"}})],
            )
            .await
            .unwrap();
        let (events, last, more) = restarted.read(&db, "j", 0, 10).await.unwrap();
        assert_eq!((last, more), (3, false));
        assert_eq!(events[2]["data"]["text"], json!("kept"));
        let raw = fs::read_to_string(restarted.stream_path("j")).unwrap();
        assert_eq!(raw.lines().count(), 3);
        assert!(!raw.contains("lost"));
    }

    #[tokio::test]
    async fn a_read_equals_the_line_scan_at_every_cursor_and_limit() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = transcript(&dir, 25).await;
        for after in [0, 1, 7, 24, 25, 26, 99] {
            for limit in [1, 5, 500] {
                let first = store.read(&db, "j", after, limit).await.unwrap();
                assert_eq!(
                    first,
                    line_scan(&store.stream_path("j"), 25, after, limit),
                    "after {after} limit {limit}"
                );
                // A second read at the same cursor uses the cache and must agree.
                assert_eq!(
                    store.read(&db, "j", after, limit).await.unwrap(),
                    first,
                    "after {after} limit {limit}"
                );
            }
        }
    }

    #[tokio::test]
    async fn read_pages_chain_through_cached_cursors() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = transcript(&dir, 23).await;
        let mut seen = Vec::new();
        let (mut after, mut more) = (0, true);
        while more {
            let (events, last, has_more) = store.read(&db, "j", after, 5).await.unwrap();
            seen.extend(seqs(&events));
            (after, more) = (last, has_more);
        }
        assert_eq!(seen, (1..=23).collect::<Vec<i64>>());
        assert!(!store.cursor_seqs("j").is_empty());
    }

    #[tokio::test]
    async fn a_read_after_a_restart_scans_once_and_matches() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = transcript(&dir, 25).await;
        let expected = line_scan(&store.stream_path("j"), 25, 10, 5);
        db.close();
        let reopened = Database::open(&dir.path().join("refract.db")).unwrap();
        let fresh = Transcripts::for_database(&reopened);
        assert!(fresh.cursor_seqs("j").is_empty());
        assert_eq!(fresh.read(&reopened, "j", 10, 5).await.unwrap(), expected);
        assert_eq!(fresh.cursor_seqs("j"), [10, 15]);
        assert_eq!(fresh.read(&reopened, "j", 10, 5).await.unwrap(), expected);
    }

    #[tokio::test]
    async fn a_read_after_remove_returns_nothing_and_drops_the_cursors() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = transcript(&dir, 25).await;
        store.read(&db, "j", 0, 10).await.unwrap();
        assert_eq!(store.cursor_seqs("j"), [10]);
        store.remove("j").unwrap();
        assert_eq!(
            store.read(&db, "j", 10, 5).await.unwrap(),
            (Vec::new(), 10, false)
        );
        assert!(store.cursor_seqs("j").is_empty());
        assert!(!store.has_offset("j"));
        // Removing a job without files is no error.
        store.remove("j").unwrap();
    }

    #[tokio::test]
    async fn a_read_ignores_an_uncommitted_partial_tail() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = transcript(&dir, 3).await;
        store.read(&db, "j", 0, 2).await.unwrap();
        let mut handle = OpenOptions::new()
            .append(true)
            .open(store.stream_path("j"))
            .unwrap();
        handle
            .write_all(b"{\"kind\": \"text\", \"data\": {\"te")
            .unwrap();
        drop(handle);
        let (events, last, more) = store.read(&db, "j", 2, 500).await.unwrap();
        assert_eq!((seqs(&events), last, more), (vec![3], 3, false));
        assert_eq!(
            store.read(&db, "j", 3, 500).await.unwrap(),
            (Vec::new(), 3, false)
        );
        // The next append overwrites the partial tail and the cursor stays valid.
        store
            .append(
                &db,
                "j",
                vec![json!({"kind": "text", "data": {"text": "next"}})],
            )
            .await
            .unwrap();
        let (events, _, _) = store.read(&db, "j", 3, 500).await.unwrap();
        assert_eq!(seqs(&events), [4]);
        assert_eq!(events[0]["data"]["text"], json!("next"));
    }

    #[tokio::test]
    async fn a_line_that_is_not_a_json_object_reads_as_an_invalid_event() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = transcript(&dir, 4).await;
        fs::write(
            store.stream_path("j"),
            b"{\"kind\": \"text\", \"data\": {}}\n\xff not json\n[1, 2]\n7\n",
        )
        .unwrap();
        let (events, last, more) = store.read(&db, "j", 0, 500).await.unwrap();
        let kinds: Vec<&str> = events
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["text", "invalid", "invalid", "invalid"]);
        assert_eq!((last, more), (4, false));
        assert_eq!(
            events[1],
            serde_json::from_value::<Row>(json!({"kind": "invalid", "data": {}, "seq": 2}))
                .unwrap()
        );
    }

    #[tokio::test]
    async fn a_cache_hit_seeks_instead_of_reading_the_lines_before_the_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = transcript(&dir, 1000).await;
        let (_, cursor, _) = store.read(&db, "j", 0, 900).await.unwrap();
        assert_eq!(cursor, 900);
        // Blank the lines before the cursor, keeping the newline that ends line 900. A scan would lose its place.
        let path = store.stream_path("j");
        let mut bytes = fs::read(&path).unwrap();
        let offset: usize = bytes
            .split_inclusive(|byte| *byte == b'\n')
            .take(900)
            .map(<[u8]>::len)
            .sum();
        bytes[..offset - 1].fill(b'x');
        fs::write(&path, bytes).unwrap();
        let (events, last, more) = store.read(&db, "j", cursor, 50).await.unwrap();
        assert_eq!(
            (events[0]["seq"].as_i64().unwrap(), last, more),
            (901, 950, true)
        );
        assert_eq!(events[0]["data"]["text"], json!("é901"));
    }

    #[tokio::test]
    async fn a_finished_job_keeps_no_cursors() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = transcript(&dir, 25).await;
        store.read(&db, "j", 0, 10).await.unwrap();
        assert_eq!(store.cursor_seqs("j"), [10]);
        let args = FinishJob {
            result: "done".to_owned(),
            target: "primary".to_owned(),
            ..FinishJob::default()
        };
        assert!(jobs::finish(&db, "j", "succeeded", args).await.unwrap());
        store.write_result("j", "done").unwrap();
        let (events, last, more) = store.read(&db, "j", 10, 5).await.unwrap();
        assert_eq!(
            (events[0]["seq"].as_i64().unwrap(), last, more),
            (11, 15, true)
        );
        assert!(store.cursor_seqs("j").is_empty());
    }

    #[tokio::test]
    async fn a_read_of_a_terminal_job_adds_no_cursor_even_before_its_result_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = transcript(&dir, 25).await;
        let args = FinishJob {
            result: "done".to_owned(),
            target: "primary".to_owned(),
            ..FinishJob::default()
        };
        jobs::finish(&db, "j", "succeeded", args).await.unwrap();
        store.read(&db, "j", 0, 10).await.unwrap();
        store.read(&db, "j", 10, 10).await.unwrap();
        assert!(store.cursor_seqs("j").is_empty());
    }

    #[tokio::test]
    async fn a_cursor_of_a_read_that_started_before_a_drop_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let (_db, store) = transcript(&dir, 25).await;
        let epoch = store.epoch();
        store.remember_for_test("j", 5, 100, epoch);
        assert_eq!(store.cursor_seqs("j"), [5]);
        // write_result drops the cursors of the job and starts a new epoch.
        store.write_result("j", "done").unwrap();
        assert_eq!(store.epoch(), epoch + 1);
        assert!(store.cursor_seqs("j").is_empty());
        store.remember_for_test("j", 7, 140, epoch);
        assert!(store.cursor_seqs("j").is_empty());
        store.remember_for_test("j", 7, 140, store.epoch());
        assert_eq!(store.cursor_seqs("j"), [7]);
    }

    #[tokio::test]
    async fn a_job_keeps_at_most_eight_recent_cursors() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = transcript(&dir, 100).await;
        for after in 0..100 {
            store.read(&db, "j", after, 1).await.unwrap();
        }
        let cursors = store.cursor_seqs("j");
        assert!(cursors.len() <= 8);
        assert_eq!(cursors, (93..=100).collect::<Vec<i64>>());
        // The latest cursors still hit: a replaced file is detected and nothing is read from it.
        fs::write(store.stream_path("j"), b"").unwrap();
        assert_eq!(
            store.read(&db, "j", 99, 5).await.unwrap().0,
            Vec::<Row>::new()
        );
    }

    #[tokio::test]
    async fn a_read_rescans_when_the_file_was_replaced_under_a_cached_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = transcript(&dir, 10).await;
        store.read(&db, "j", 0, 5).await.unwrap();
        let path = store.stream_path("j");
        let replaced: Vec<u8> = (0..10)
            .flat_map(|index| {
                let mut line = serde_json::to_vec(
                    &json!({"kind": "text", "data": {"text": "x".repeat(30 + 7 * index)}}),
                )
                .unwrap();
                line.push(b'\n');
                line
            })
            .collect();
        fs::write(&path, replaced).unwrap();
        let read = store.read(&db, "j", 5, 500).await.unwrap();
        assert_eq!(read, line_scan(&path, 10, 5, 500));
        assert_eq!(seqs(&read.0), [6, 7, 8, 9, 10]);
    }

    #[tokio::test]
    async fn a_read_never_waits_for_the_append_lock() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = transcript(&dir, 25).await;
        let (release, holder) = hold_stripe(&store, "j");
        let first = tokio::time::timeout(LIMIT_WAIT, store.read(&db, "j", 0, 5))
            .await
            .expect("no wait")
            .unwrap();
        let second = tokio::time::timeout(LIMIT_WAIT, store.read(&db, "j", 5, 5))
            .await
            .expect("no wait")
            .unwrap();
        assert_eq!((first.1, second.1), (5, 10));
        release.send(()).unwrap();
        holder.join().unwrap();
    }

    #[tokio::test]
    async fn a_limit_equal_to_the_remaining_count_reports_no_more() {
        for limit in [25, 24, 1] {
            let dir = tempfile::tempdir().unwrap();
            let (db, store) = transcript(&dir, 25).await;
            let after = 25 - limit;
            let (events, last, more) = store.read(&db, "j", after, limit).await.unwrap();
            assert_eq!(
                (seqs(&events), last, more),
                ((after + 1..=25).collect::<Vec<i64>>(), 25, false),
                "limit {limit}"
            );
        }
    }

    #[tokio::test]
    async fn five_hundred_and_one_events_page_at_limit_500() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = transcript(&dir, 501).await;
        let (first, last, more) = store.read(&db, "j", 0, 500).await.unwrap();
        let (second, last_second, more_second) = store.read(&db, "j", last, 500).await.unwrap();
        assert_eq!((first.len(), last, more), (500, 500, true));
        assert_eq!(
            (seqs(&second), last_second, more_second),
            (vec![501], 501, false)
        );
    }

    #[tokio::test]
    async fn a_read_of_an_unknown_job_or_a_missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = setup(&dir, &["j"]).await;
        assert_eq!(
            store.read(&db, "missing", 0, 10).await.unwrap(),
            (Vec::new(), 0, false)
        );
        assert_eq!(
            store.read(&db, "j", 3, 10).await.unwrap(),
            (Vec::new(), 3, false)
        );
    }

    #[tokio::test]
    async fn the_result_file_is_written_whole_and_remove_deletes_the_stream_and_the_result() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = transcript(&dir, 2).await;
        store.write_result("j", "first answer").unwrap();
        store.write_result("j", "answer é").unwrap();
        assert_eq!(
            store.result_path("j"),
            dir.path().join("results").join("j.md")
        );
        assert_eq!(
            fs::read_to_string(store.result_path("j")).unwrap(),
            "answer é"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(store.result_path("j"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        store.remove("j").unwrap();
        assert!(!store.stream_path("j").exists());
        assert!(!store.result_path("j").exists());
        assert_eq!(
            store.read(&db, "j", 0, 10).await.unwrap(),
            (Vec::new(), 0, false)
        );
    }

    fn tail_view(events: &[Row]) -> Vec<(i64, String)> {
        events
            .iter()
            .map(|event| {
                (
                    event["seq"].as_i64().unwrap(),
                    event["data"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    fn tail_events(range: std::ops::RangeInclusive<i64>) -> Vec<Value> {
        range
            .map(|index| json!({"kind": "text", "data": format!("evt-{index}")}))
            .collect()
    }

    #[tokio::test]
    async fn a_tail_returns_the_last_events_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = setup(&dir, &["j"]).await;
        assert!(store.tail(&db, "j", 3, None).await.unwrap().is_empty());
        store.append(&db, "j", tail_events(1..=2)).await.unwrap();
        assert_eq!(
            tail_view(&store.tail(&db, "j", 3, None).await.unwrap()),
            [(1, "evt-1".to_owned()), (2, "evt-2".to_owned())]
        );
        store.append(&db, "j", tail_events(3..=10)).await.unwrap();
        let last_three = [
            (8, "evt-8".to_owned()),
            (9, "evt-9".to_owned()),
            (10, "evt-10".to_owned()),
        ];
        assert_eq!(
            tail_view(&store.tail(&db, "j", 3, None).await.unwrap()),
            last_three
        );
        assert!(store.tail(&db, "j", 0, None).await.unwrap().is_empty());
        assert!(
            store
                .tail(&db, "missing", 3, None)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_tail_stops_at_the_committed_count_and_ignores_later_lines() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = setup(&dir, &["j"]).await;
        store.append(&db, "j", tail_events(1..=5)).await.unwrap();
        let mut handle = OpenOptions::new()
            .append(true)
            .open(store.stream_path("j"))
            .unwrap();
        handle
            .write_all(b"{\"kind\": \"text\", \"data\": \"evt-6\"}\n{\"kind\": \"te")
            .unwrap();
        drop(handle);
        let view = tail_view(&store.tail(&db, "j", 3, None).await.unwrap());
        assert_eq!(
            view,
            [
                (3, "evt-3".to_owned()),
                (4, "evt-4".to_owned()),
                (5, "evt-5".to_owned())
            ]
        );
        // A caller that knows an older committed count gets the older window, also from the offset cache.
        let view = tail_view(&store.tail(&db, "j", 2, Some(4)).await.unwrap());
        assert_eq!(view, [(3, "evt-3".to_owned()), (4, "evt-4".to_owned())]);
    }

    #[tokio::test]
    async fn a_cold_tail_warms_the_offset_cache_and_a_later_tail_follows_new_appends() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = setup(&dir, &["j"]).await;
        store.append(&db, "j", tail_events(1..=5)).await.unwrap();
        let cold = Transcripts::for_database(&db);
        assert!(!cold.has_offset("j"));
        let first = tail_view(&cold.tail(&db, "j", 3, None).await.unwrap());
        assert_eq!(
            first,
            [
                (3, "evt-3".to_owned()),
                (4, "evt-4".to_owned()),
                (5, "evt-5".to_owned())
            ]
        );
        assert!(cold.has_offset("j"));
        cold.append(&db, "j", tail_events(6..=7)).await.unwrap();
        let second = tail_view(&cold.tail(&db, "j", 3, None).await.unwrap());
        assert_eq!(
            second,
            [
                (5, "evt-5".to_owned()),
                (6, "evt-6".to_owned()),
                (7, "evt-7".to_owned())
            ]
        );
    }

    #[tokio::test]
    async fn a_tail_reads_lines_larger_than_the_chunk_size_and_rescans_a_replaced_file() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = setup(&dir, &["j"]).await;
        let big = "y".repeat(3 * TAIL_CHUNK as usize);
        let events: Vec<Value> = (1..=4)
            .map(|index| json!({"kind": "text", "data": format!("{index}{big}")}))
            .collect();
        store.append(&db, "j", events).await.unwrap();
        let cached = store.tail(&db, "j", 2, None).await.unwrap();
        assert_eq!(seqs(&cached), [3, 4]);
        assert!(cached[1]["data"].as_str().unwrap().starts_with('4'));
        let replaced: Vec<u8> = (1..=4)
            .flat_map(|index| {
                format!("{{\"kind\": \"text\", \"data\": \"new-{index}\"}}\n").into_bytes()
            })
            .collect();
        fs::write(store.stream_path("j"), replaced).unwrap();
        assert_eq!(
            tail_view(&store.tail(&db, "j", 2, None).await.unwrap()),
            [(3, "new-3".to_owned()), (4, "new-4".to_owned())]
        );
    }

    #[tokio::test]
    async fn a_tail_maps_invalid_lines_and_returns_nothing_for_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = setup(&dir, &["j"]).await;
        store.append(&db, "j", tail_events(1..=2)).await.unwrap();
        fs::write(
            store.stream_path("j"),
            b"\xff\n{\"kind\": \"text\", \"data\": \"ok\"}\r\n",
        )
        .unwrap();
        let events = Transcripts::for_database(&db)
            .tail(&db, "j", 5, None)
            .await
            .unwrap();
        assert_eq!(events[0]["kind"], json!("invalid"));
        assert_eq!(events[1]["data"], json!("ok"));
        store.remove("j").unwrap();
        assert!(store.tail(&db, "j", 5, Some(2)).await.unwrap().is_empty());
    }

    /// Tail on this thread, so that `READ_STATS` counts the work, and return the events with that work.
    fn counted_tail(
        store: &Transcripts,
        db: &Database,
        job_id: &str,
        limit: i64,
        committed: Option<i64>,
    ) -> (Vec<Row>, ReadStats) {
        let conn = Connection::open(db.path()).unwrap();
        READ_STATS.set(ReadStats::default());
        let events = store.tail_in(&conn, job_id, limit, committed).unwrap();
        (events, READ_STATS.get())
    }

    fn cached_offset(store: &Transcripts, job_id: &str) -> Option<Offset> {
        lock(&store.inner.offsets[Transcripts::stripe(job_id)])
            .get(job_id)
            .copied()
    }

    fn set_cached_offset(store: &Transcripts, job_id: &str, offset: Offset) {
        lock(&store.inner.offsets[Transcripts::stripe(job_id)]).insert(job_id.to_owned(), offset);
    }

    async fn commit(db: &Database, job_id: &str, count: i64) {
        let query = format!("UPDATE jobs SET events_committed={count} WHERE id='{job_id}'");
        db.write(move |tx| tx.execute_batch(&query)).await.unwrap();
    }

    fn long_events(count: usize) -> Vec<Value> {
        (1..=count)
            .map(|index| json!({"kind": "text", "data": format!("line-{index}-{}", "x".repeat(120))}))
            .collect()
    }

    #[tokio::test]
    async fn a_tail_handles_crlf_lines_on_the_cold_and_the_cached_path() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = setup(&dir, &["j"]).await;
        let payload: String = (1..=5)
            .map(|index| format!("{{\"kind\": \"text\", \"data\": \"win-{index}\"}}\r\n"))
            .collect();
        fs::create_dir_all(store.stream_path("j").parent().unwrap()).unwrap();
        fs::write(
            store.stream_path("j"),
            format!("{payload}{{\"kind\": \"partial\""),
        )
        .unwrap();
        commit(&db, "j", 5).await;
        let expected = [
            (3, "win-3".to_owned()),
            (4, "win-4".to_owned()),
            (5, "win-5".to_owned()),
        ];
        let (cold, stats) = counted_tail(&store, &db, "j", 3, None);
        assert_eq!((tail_view(&cold), stats.scans), (expected.to_vec(), 1));
        set_cached_offset(&store, "j", (5, payload.len() as u64));
        let (warm, stats) = counted_tail(&store, &db, "j", 3, None);
        assert_eq!((tail_view(&warm), stats.scans), (expected.to_vec(), 0));
    }

    #[tokio::test]
    async fn a_tail_from_a_known_offset_reads_a_bounded_window_and_parses_only_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = setup(&dir, &["j"]).await;
        store.append(&db, "j", long_events(1000)).await.unwrap();
        assert!(fs::metadata(store.stream_path("j")).unwrap().len() > 100_000);
        let (events, stats) = counted_tail(&store, &db, "j", 3, None);
        assert_eq!(seqs(&events), [998, 999, 1000]);
        assert!(stats.tail_bytes < 20_000, "{stats:?}");
        assert_eq!((stats.scans, stats.parsed), (0, 3));
        // A new store has no offset, so it scans, but still parses only the lines it returns.
        let cold = Transcripts::for_database(&db);
        let (events, stats) = counted_tail(&cold, &db, "j", 3, None);
        assert_eq!(seqs(&events), [998, 999, 1000]);
        assert_eq!((stats.scans, stats.parsed), (1, 3));
    }

    #[tokio::test]
    async fn a_cold_tail_caches_the_end_offset_so_the_next_tail_reads_a_bounded_window() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = setup(&dir, &["j"]).await;
        store.append(&db, "j", long_events(1000)).await.unwrap();
        let size = fs::metadata(store.stream_path("j")).unwrap().len();
        let cold = Transcripts::for_database(&db);
        assert_eq!(cached_offset(&cold, "j"), None);
        let (first, stats) = counted_tail(&cold, &db, "j", 3, None);
        assert_eq!((seqs(&first), stats.scans), (vec![998, 999, 1000], 1));
        assert_eq!(cached_offset(&cold, "j"), Some((1000, size)));
        let (second, stats) = counted_tail(&cold, &db, "j", 3, None);
        assert_eq!((seqs(&second), stats.scans), (vec![998, 999, 1000], 0));
        assert!(stats.tail_bytes < 20_000, "{stats:?}");
    }

    #[tokio::test]
    async fn a_tail_keeps_the_read_cursors_and_does_not_wait_for_a_held_stripe() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = setup(&dir, &["j"]).await;
        store.append(&db, "j", tail_events(1..=10)).await.unwrap();
        store.read(&db, "j", 0, 5).await.unwrap();
        let cursors = store.cursor_seqs("j");
        assert_eq!(cursors, [5]);
        let (release, holder) = hold_stripe(&store, "j");
        let events = tokio::time::timeout(LIMIT_WAIT, store.tail(&db, "j", 3, None)).await;
        release.send(()).unwrap();
        holder.join().unwrap();
        let events = events.expect("a tail does not wait for an append").unwrap();
        assert_eq!(seqs(&events), [8, 9, 10]);
        assert_eq!(store.cursor_seqs("j"), cursors);
    }

    #[tokio::test]
    async fn an_offset_cached_by_a_tail_is_reused_by_a_later_append() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = setup(&dir, &["j"]).await;
        store.append(&db, "j", tail_events(1..=5)).await.unwrap();
        let committed_size = fs::metadata(store.stream_path("j")).unwrap().len();
        OpenOptions::new()
            .append(true)
            .open(store.stream_path("j"))
            .unwrap()
            .write_all(b"{\"kind\": \"text\", \"data\": \"crash-tail")
            .unwrap();

        let reopened = Transcripts::for_database(&db);
        let (first, _) = counted_tail(&reopened, &db, "j", 3, None);
        assert_eq!(seqs(&first), [3, 4, 5]);
        assert_eq!(cached_offset(&reopened, "j"), Some((5, committed_size)));

        let mut conn = Connection::open(db.path()).unwrap();
        let tx = conn.transaction().unwrap();
        READ_STATS.set(ReadStats::default());
        reopened.append_in(&tx, "j", &tail_events(6..=7)).unwrap();
        assert_eq!(READ_STATS.get().offset_scans, 0);
        tx.commit().unwrap();

        let (after, _) = counted_tail(&reopened, &db, "j", 3, None);
        assert_eq!(
            tail_view(&after),
            [
                (5, "evt-5".to_owned()),
                (6, "evt-6".to_owned()),
                (7, "evt-7".to_owned())
            ]
        );
        let (all, last, more) = reopened.read(&db, "j", 0, 20).await.unwrap();
        assert_eq!((seqs(&all), last, more), ((1..=7).collect(), 7, false));
        let bytes = fs::read(reopened.stream_path("j")).unwrap();
        assert_eq!(bytes.iter().filter(|byte| **byte == b'\n').count(), 7);
        assert!(bytes.ends_with(b"\n"));
    }

    #[tokio::test]
    async fn a_tail_of_an_incomplete_or_unterminated_file_caches_no_offset() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = setup(&dir, &["short", "open"]).await;
        fs::create_dir_all(store.stream_path("short").parent().unwrap()).unwrap();
        let first = "{\"kind\": \"text\", \"data\": \"1\"}\n";
        let second = "{\"kind\": \"text\", \"data\": \"2\"}";
        for (job_id, content, committed) in [
            ("short", format!("{first}{second}\n"), 5),
            ("open", format!("{first}{second}"), 2),
        ] {
            fs::write(store.stream_path(job_id), content).unwrap();
            commit(&db, job_id, committed).await;
            let (events, _) = counted_tail(&store, &db, job_id, 3, None);
            assert_eq!(
                tail_view(&events),
                [(1, "1".to_owned()), (2, "2".to_owned())],
                "{job_id}"
            );
            assert_eq!(cached_offset(&store, job_id), None, "{job_id}");
        }
    }

    #[tokio::test]
    async fn a_tail_scan_replaces_an_older_offset_and_keeps_a_newer_one() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = setup(&dir, &["j"]).await;
        store.append(&db, "j", tail_events(1..=10)).await.unwrap();
        let size = fs::metadata(store.stream_path("j")).unwrap().len();

        set_cached_offset(&store, "j", (3, 10));
        let (events, stats) = counted_tail(&store, &db, "j", 3, None);
        assert_eq!((seqs(&events), stats.scans), (vec![8, 9, 10], 1));
        assert_eq!(cached_offset(&store, "j"), Some((10, size)));

        // Farther ahead than a tail skips back, so this tail scans.
        let newer = (100, size + 4096);
        set_cached_offset(&store, "j", newer);
        let (events, stats) = counted_tail(&store, &db, "j", 3, Some(10));
        assert_eq!((seqs(&events), stats.scans), (vec![8, 9, 10], 1));
        assert_eq!(cached_offset(&store, "j"), Some(newer));
    }
}
