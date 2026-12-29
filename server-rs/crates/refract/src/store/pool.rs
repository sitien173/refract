//! One writer connection and pooled reader connections, each on its own thread.
//!
//! Python gives every executor thread its own connection and runs each transaction wholly on one thread. Rust keeps the
//! same guarantee with a fixed set of threads. One thread owns the writer connection and runs every write in one
//! `BEGIN IMMEDIATE` transaction, fed by a channel. `DEFAULT_SIZE` reader threads share a second channel.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, Transaction, TransactionBehavior};
use tokio::sync::oneshot;

use super::StoreError;

/// The number of reader threads, like `DEFAULT_SIZE` of the Python pool.
pub const DEFAULT_SIZE: usize = 4;
/// The wait for a locked database, in milliseconds. Python's `sqlite3.connect` default timeout is 5 seconds.
pub const BUSY_TIMEOUT_MS: u64 = 5000;
/// How often a connection that opens read-only is opened, and the wait between two attempts.
const OPEN_ATTEMPTS: usize = 5;
const OPEN_RETRY_DELAY: Duration = Duration::from_millis(20);

type Task = Box<dyn FnOnce(&mut Connection) + Send + 'static>;

struct Lanes {
    writer: Sender<Task>,
    readers: Sender<Task>,
}

/// One writer connection behind a channel plus pooled readers, all in WAL mode.
pub struct Pool {
    path: PathBuf,
    lanes: Mutex<Option<Lanes>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

/// Apply the pragmas of the Python pool: WAL, `synchronous=NORMAL`, and foreign keys, with a busy timeout.
fn configure(connection: &Connection) -> rusqlite::Result<()> {
    connection.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))?;
    connection.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    connection.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON")?;
    Ok(())
}

fn open_writer(path: &Path) -> rusqlite::Result<Connection> {
    open_writable(|| {
        let connection = Connection::open(path)?;
        configure(&connection)?;
        Ok(connection)
    })
}

/// Open a connection again while SQLite opens a file of the database read-only.
///
/// On Windows, another process that copies or deletes the file can refuse a read-write open. SQLite then opens it
/// read-only, and every later write on that connection fails. A database that stays read-only is still returned for
/// its reads.
fn open_writable(open: impl Fn() -> rusqlite::Result<Connection>) -> rusqlite::Result<Connection> {
    for _ in 1..OPEN_ATTEMPTS {
        let connection = open()?;
        if !is_read_only(&connection)? {
            return Ok(connection);
        }
        drop(connection);
        thread::sleep(OPEN_RETRY_DELAY);
    }
    open()
}

/// Whether SQLite opened the database or its -wal read-only.
///
/// `BEGIN IMMEDIATE` fails for a read-only -wal, but only reads when the main file is read-only. A lock of another
/// writer does not count, and the call never waits for it.
fn is_read_only(connection: &Connection) -> rusqlite::Result<bool> {
    if connection.is_readonly("main")? {
        return Ok(true);
    }
    connection.busy_timeout(Duration::ZERO)?;
    let begun = connection.execute_batch("BEGIN IMMEDIATE; ROLLBACK");
    connection.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))?;
    Ok(begun.is_err_and(|error| error.sqlite_error_code() == Some(ErrorCode::ReadOnly)))
}

/// A reader also sets `query_only`, so SQLite itself rejects a write on a reader connection.
fn open_reader(path: &Path) -> rusqlite::Result<Connection> {
    let connection = open_writer(path)?;
    connection.execute_batch("PRAGMA query_only=ON")?;
    Ok(connection)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Pool {
    /// Open the writer and `size` reader connections and start their threads. A failure to open a connection is returned.
    pub fn new(path: &Path, size: usize) -> Result<Pool, StoreError> {
        let writer_connection = open_writer(path)?;
        let mut reader_connections = Vec::with_capacity(size.max(1));
        for _ in 0..size.max(1) {
            reader_connections.push(open_reader(path)?);
        }
        let (writer, writer_tasks) = mpsc::channel::<Task>();
        let (readers, reader_tasks) = mpsc::channel::<Task>();
        let reader_tasks = Arc::new(Mutex::new(reader_tasks));
        let mut threads = Vec::new();
        threads.push(spawn_worker(
            "refract-db-writer".to_string(),
            writer_connection,
            Arc::new(Mutex::new(writer_tasks)),
        )?);
        for (index, connection) in reader_connections.into_iter().enumerate() {
            threads.push(spawn_worker(
                format!("refract-db-reader-{index}"),
                connection,
                Arc::clone(&reader_tasks),
            )?);
        }
        Ok(Pool {
            path: path.to_path_buf(),
            lanes: Mutex::new(Some(Lanes { writer, readers })),
            threads: Mutex::new(threads),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn submit(&self, write: bool, task: Task) -> Result<(), StoreError> {
        let guard = lock(&self.lanes);
        let lanes = guard.as_ref().ok_or(StoreError::Closed)?;
        let lane = if write { &lanes.writer } else { &lanes.readers };
        lane.send(task).map_err(|_| StoreError::Closed)
    }

    fn dispatch<T: Send + 'static>(
        &self,
        write: bool,
        run: impl FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<oneshot::Receiver<Result<T, StoreError>>, StoreError> {
        let (reply, receiver) = oneshot::channel();
        self.submit(
            write,
            Box::new(move |connection| {
                let outcome = catch_unwind(AssertUnwindSafe(|| run(connection))).unwrap_or_else(
                    |payload: Box<dyn Any + Send>| {
                        drop(payload);
                        Err(StoreError::Panicked)
                    },
                );
                // The caller may have given up. The work still finished, like a shielded Python executor call.
                let _ = reply.send(outcome);
            }),
        )?;
        Ok(receiver)
    }

    /// Run `f` on a reader connection.
    pub async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, StoreError> {
        let receiver = self.dispatch(false, move |connection| Ok(f(connection)?))?;
        receiver.await.unwrap_or(Err(StoreError::Closed))
    }

    /// Run `f` in one `BEGIN IMMEDIATE` transaction on the writer connection.
    /// The transaction commits when `f` returns Ok and rolls back otherwise.
    pub async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Transaction) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, StoreError> {
        let receiver = self.dispatch(true, move |connection| run_write(connection, f))?;
        receiver.await.unwrap_or(Err(StoreError::Closed))
    }

    /// The blocking form of `read`, for code that runs outside an async task.
    pub fn read_blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, StoreError> {
        let receiver = self.dispatch(false, move |connection| Ok(f(connection)?))?;
        receiver.blocking_recv().unwrap_or(Err(StoreError::Closed))
    }

    /// The blocking form of `write`, for code that runs outside an async task.
    pub fn write_blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Transaction) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, StoreError> {
        let receiver = self.dispatch(true, move |connection| run_write(connection, f))?;
        receiver.blocking_recv().unwrap_or(Err(StoreError::Closed))
    }

    /// Stop accepting work, finish the queued work, and close every connection.
    pub fn close(&self) {
        drop(lock(&self.lanes).take());
        let threads = std::mem::take(&mut *lock(&self.threads));
        for thread in threads {
            let _ = thread.join();
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.close();
    }
}

fn spawn_worker(
    name: String,
    mut connection: Connection,
    tasks: Arc<Mutex<Receiver<Task>>>,
) -> Result<JoinHandle<()>, StoreError> {
    Ok(thread::Builder::new().name(name).spawn(move || {
        loop {
            // The lock covers only the wait for the next task, never the task itself.
            let task = lock(&tasks).recv();
            match task {
                Ok(task) => task(&mut connection),
                Err(_) => break,
            }
        }
    })?)
}

/// BEGIN IMMEDIATE, then commit on success or roll back on error.
fn run_write<T>(
    connection: &mut Connection,
    f: impl FnOnce(&Transaction) -> rusqlite::Result<T>,
) -> Result<T, StoreError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    match f(&transaction) {
        Ok(value) => {
            transaction.commit()?;
            Ok(value)
        }
        // Dropping the transaction rolls it back.
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Barrier, mpsc};
    use std::time::Instant;

    use rusqlite::OpenFlags;

    use super::*;
    use crate::store::schema::initialize;

    fn open(dir: &tempfile::TempDir, size: usize) -> Arc<Pool> {
        let path = dir.path().join("refract.db");
        initialize(&path).unwrap();
        Arc::new(Pool::new(&path, size).unwrap())
    }

    fn thread_name() -> String {
        thread::current().name().unwrap_or("").to_string()
    }

    #[test]
    fn pragmas_equal_the_python_values() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open(&dir, DEFAULT_SIZE);
        let pragma = |connection: &Connection, name: &str| -> String {
            connection
                .query_row(&format!("PRAGMA {name}"), [], |row| {
                    row.get::<_, rusqlite::types::Value>(0)
                })
                .map(|value| match value {
                    rusqlite::types::Value::Integer(number) => number.to_string(),
                    rusqlite::types::Value::Text(text) => text,
                    other => format!("{other:?}"),
                })
                .unwrap()
        };
        let reader = pool
            .read_blocking(move |connection| {
                Ok([
                    "journal_mode",
                    "synchronous",
                    "foreign_keys",
                    "busy_timeout",
                    "query_only",
                ]
                .map(|name| pragma(connection, name)))
            })
            .unwrap();
        assert_eq!(reader, ["wal", "1", "1", "5000", "1"]);
        let writer = pool
            .write_blocking(move |tx| {
                Ok([
                    "journal_mode",
                    "synchronous",
                    "foreign_keys",
                    "busy_timeout",
                    "query_only",
                ]
                .map(|name| pragma(tx, name)))
            })
            .unwrap();
        assert_eq!(writer, ["wal", "1", "1", "5000", "0"]);
        assert_eq!(BUSY_TIMEOUT_MS, 5000);
    }

    #[test]
    fn a_connection_that_opens_read_only_is_opened_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        initialize(&path).unwrap();
        let read_only = || Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY);
        let opened = Cell::new(0);
        let connection = open_writable(|| {
            opened.set(opened.get() + 1);
            if opened.get() < 3 {
                read_only()
            } else {
                Connection::open(&path)
            }
        })
        .unwrap();
        assert_eq!(opened.get(), 3);
        assert!(!is_read_only(&connection).unwrap());
        // A database that stays read-only still opens, for its reads.
        assert!(is_read_only(&open_writable(read_only).unwrap()).unwrap());
    }

    #[test]
    fn a_locked_database_does_not_count_as_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        initialize(&path).unwrap();
        let holder = open_writer(&path).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        let started = Instant::now();
        assert!(!is_read_only(&Connection::open(&path).unwrap()).unwrap());
        assert!(started.elapsed() < Duration::from_millis(BUSY_TIMEOUT_MS));
    }

    #[test]
    fn a_reader_connection_cannot_write() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open(&dir, 2);
        let error = pool
            .read_blocking(|connection| {
                connection.execute(
                    "INSERT INTO projects(id, root, created_at) VALUES ('p', '/p', 'now')",
                    [],
                )
            })
            .unwrap_err();
        assert!(error.to_string().contains("readonly"), "{error}");
    }

    #[test]
    fn every_write_runs_in_one_immediate_transaction_on_the_writer_thread() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open(&dir, 2);
        let (in_transaction, name) = pool
            .write_blocking(|tx| {
                tx.execute(
                    "INSERT INTO projects(id, root, created_at) VALUES ('p', '/p', 'now')",
                    [],
                )?;
                Ok((!tx.is_autocommit(), thread_name()))
            })
            .unwrap();
        assert!(in_transaction);
        assert_eq!(name, "refract-db-writer");
        // BEGIN IMMEDIATE takes the write lock at once: another connection cannot write while a write closure runs.
        let path = pool.path().to_path_buf();
        let (started, started_rx) = mpsc::channel::<()>();
        let (release, release_rx) = mpsc::channel::<()>();
        let holder = Arc::clone(&pool);
        let handle = thread::spawn(move || {
            holder
                .write_blocking(move |_tx| {
                    started.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(())
                })
                .unwrap();
        });
        started_rx.recv().unwrap();
        let other = Connection::open(&path).unwrap();
        other.busy_timeout(Duration::from_millis(0)).unwrap();
        let blocked = other.execute_batch("BEGIN IMMEDIATE");
        assert!(blocked.is_err(), "the writer holds the write lock");
        release.send(()).unwrap();
        handle.join().unwrap();
        other.execute_batch("BEGIN IMMEDIATE; ROLLBACK").unwrap();
    }

    #[test]
    fn a_transaction_rolls_back_on_error_and_commits_on_success() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open(&dir, 2);
        let error = pool
            .write_blocking(|tx| {
                tx.execute(
                    "INSERT INTO projects(id, root, created_at) VALUES ('p', '/p', 'now')",
                    [],
                )?;
                tx.execute("INSERT INTO nowhere VALUES (1)", [])
            })
            .unwrap_err();
        assert!(matches!(error, StoreError::Sqlite(_)));
        let count = |pool: &Pool| {
            pool.read_blocking(|c| {
                c.query_row("SELECT COUNT(*) FROM projects", [], |row| {
                    row.get::<_, i64>(0)
                })
            })
            .unwrap()
        };
        assert_eq!(count(&pool), 0);
        pool.write_blocking(|tx| {
            tx.execute(
                "INSERT INTO projects(id, root, created_at) VALUES ('p', '/p', 'now')",
                [],
            )
        })
        .unwrap();
        assert_eq!(count(&pool), 1);
    }

    #[test]
    fn a_panic_in_a_write_rolls_back_and_the_pool_keeps_working() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open(&dir, 2);
        let error = pool
            .write_blocking(|tx| -> rusqlite::Result<()> {
                tx.execute(
                    "INSERT INTO projects(id, root, created_at) VALUES ('p', '/p', 'now')",
                    [],
                )?;
                panic!("boom");
            })
            .unwrap_err();
        assert!(matches!(error, StoreError::Panicked));
        let total: i64 = pool
            .read_blocking(|c| c.query_row("SELECT COUNT(*) FROM projects", [], |row| row.get(0)))
            .unwrap();
        assert_eq!(total, 0);
        assert_eq!(pool.write_blocking(|_| Ok(1)).unwrap(), 1);
    }

    #[tokio::test]
    async fn reads_run_on_a_fixed_set_of_threads_and_writes_on_one() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open(&dir, 3);
        let barrier = Arc::new(Barrier::new(3));
        let reads = (0..3).map(|_| {
            let barrier = Arc::clone(&barrier);
            let pool = Arc::clone(&pool);
            async move {
                pool.read(move |_| {
                    barrier.wait();
                    Ok(thread::current().id())
                })
                .await
                .unwrap()
            }
        });
        let ids = futures_join(reads).await;
        assert_eq!(ids.into_iter().collect::<HashSet<_>>().len(), 3);

        let mut writers = HashSet::new();
        for index in 0..12 {
            let name = pool
                .write(move |tx| {
                    tx.execute(
                        "INSERT INTO projects(id, root, created_at) VALUES (?1, ?2, 'now')",
                        [index.to_string(), format!("/{index}")],
                    )?;
                    Ok(thread_name())
                })
                .await
                .unwrap();
            writers.insert(name);
        }
        assert_eq!(writers, HashSet::from(["refract-db-writer".to_string()]));
        let total: i64 = pool
            .read(|c| c.query_row("SELECT COUNT(*) FROM projects", [], |row| row.get(0)))
            .await
            .unwrap();
        assert_eq!(total, 12);
        let mut names = HashSet::new();
        for _ in 0..12 {
            names.insert(pool.read(|_| Ok(thread_name())).await.unwrap());
        }
        assert!(
            names.len() <= 3
                && names
                    .iter()
                    .all(|name| name.starts_with("refract-db-reader-"))
        );
    }

    /// Poll the futures together without a futures crate.
    async fn futures_join<T: Send + 'static>(
        futures: impl Iterator<Item = impl std::future::Future<Output = T> + Send + 'static>,
    ) -> Vec<T> {
        let tasks: Vec<_> = futures.map(tokio::spawn).collect();
        let mut out = Vec::new();
        for task in tasks {
            out.push(task.await.unwrap());
        }
        out
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_writers_serialize_and_every_row_lands() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open(&dir, 4);
        let writes = (0..20).map(|index| {
            let pool = Arc::clone(&pool);
            async move {
                pool.write(move |tx| {
                    tx.execute(
                        "INSERT INTO projects(id, root, created_at) VALUES (?1, ?2, 'now')",
                        [index.to_string(), format!("/{index}")],
                    )
                })
                .await
                .unwrap();
            }
        });
        futures_join(writes).await;
        let total: i64 = pool
            .read(|c| c.query_row("SELECT COUNT(*) FROM projects", [], |row| row.get(0)))
            .await
            .unwrap();
        assert_eq!(total, 20);
    }

    #[tokio::test]
    async fn a_reader_is_not_blocked_by_an_open_write_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open(&dir, 2);
        let (started, started_rx) = mpsc::channel::<()>();
        let (release, release_rx) = mpsc::channel::<()>();
        let writer = Arc::clone(&pool);
        let write = tokio::spawn(async move {
            writer
                .write(move |tx| {
                    tx.execute(
                        "INSERT INTO projects(id, root, created_at) VALUES ('p', '/p', 'now')",
                        [],
                    )?;
                    started.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(())
                })
                .await
                .unwrap();
        });
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();
        let during: i64 = pool
            .read(|c| c.query_row("SELECT COUNT(*) FROM projects", [], |row| row.get(0)))
            .await
            .unwrap();
        assert_eq!(during, 0);
        release.send(()).unwrap();
        write.await.unwrap();
        let after: i64 = pool
            .read(|c| c.query_row("SELECT COUNT(*) FROM projects", [], |row| row.get(0)))
            .await
            .unwrap();
        assert_eq!(after, 1);
    }

    #[tokio::test]
    async fn close_finishes_queued_work_and_later_calls_fail_as_closed() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open(&dir, 2);
        let finished = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&finished);
        let receiver = pool
            .dispatch(true, move |connection| {
                thread::sleep(Duration::from_millis(100));
                connection.execute_batch(
                    "INSERT INTO projects(id, root, created_at) VALUES ('p', '/p', 'now')",
                )?;
                flag.store(true, Ordering::SeqCst);
                Ok(())
            })
            .unwrap();
        drop(receiver);
        pool.close();
        assert!(
            finished.load(Ordering::SeqCst),
            "close waits for the queued work"
        );
        assert!(matches!(
            pool.read(|_| Ok(())).await,
            Err(StoreError::Closed)
        ));
        assert!(matches!(
            pool.write(|_| Ok(())).await,
            Err(StoreError::Closed)
        ));
        pool.close();
        let connection = Connection::open(pool.path()).unwrap();
        let total: i64 = connection
            .query_row("SELECT COUNT(*) FROM projects", [], |row| row.get(0))
            .unwrap();
        assert_eq!(total, 1);
    }

    #[tokio::test]
    async fn a_dropped_call_still_finishes_its_work() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open(&dir, 2);
        let finished = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&finished);
        let call = pool.write(move |tx| {
            thread::sleep(Duration::from_millis(150));
            tx.execute(
                "INSERT INTO projects(id, root, created_at) VALUES ('p', '/p', 'now')",
                [],
            )?;
            flag.store(true, Ordering::SeqCst);
            Ok(())
        });
        let timed_out = tokio::time::timeout(Duration::from_millis(20), call).await;
        assert!(timed_out.is_err());
        pool.close();
        assert!(finished.load(Ordering::SeqCst));
    }

    #[test]
    fn opening_fails_when_a_connection_cannot_open() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-such-directory").join("refract.db");
        assert!(matches!(Pool::new(&missing, 2), Err(StoreError::Sqlite(_))));
    }
}
