//! Port of `server/src/refract/api/http/insights.py`: local usage analytics from retained jobs and their attempts, and the
//! `GET /dashboard/api/stats` route that serves it.
//!
//! The Python function reads the database connection directly. Here one reader closure runs the same SQL and the
//! aggregation runs on the rows that it returns. A bucket edge is `floor((utc_epoch_s + offset_s) / bucket_s) * bucket_s -
//! offset_s`, as `server/README.md` section "Stats" defines.

use std::collections::BTreeMap;

use axum::Router;
use axum::response::Response;
use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::api::http::common::{
    DashboardState, Req, api_error, api_json_response, api_runtime, dashboard_route, handler,
    store_failure,
};
use crate::api::http::repos::{REMOVED_WORKTREES_GROUP, RepoMap};
use crate::api::http::routes::python_int;
use crate::config::inspection::iso_utc;
use crate::models::TERMINAL_STATES;
use crate::store::attempts::sync as attempt_rows;
use crate::store::{Database, Row, StoreError, int_of, query_rows, repr_str, text_of};

pub const VALID_DAYS: [i64; 4] = [1, 7, 30, 365];
const MICROS: i64 = 1_000_000;

/// The backends whose `input` count already holds these cache components.
fn input_includes_cache(backend: &str) -> (bool, bool) {
    match backend {
        "codex" => (true, false),
        "claude" | "pi" => (true, true),
        _ => (false, false),
    }
}

fn bucket_seconds(days: i64) -> i64 {
    match days {
        1 => 3600,
        7 => 21600,
        _ => 86400,
    }
}

/// A failure of `get_stats`.
#[derive(Debug)]
pub enum StatsError {
    /// The `ValueError` of Python: an argument is not valid.
    Invalid(String),
    Store(StoreError),
}

impl From<StoreError> for StatsError {
    fn from(error: StoreError) -> Self {
        StatsError::Store(error)
    }
}

// ---- time --------------------------------------------------------------------------------------------------------

/// A moment in UTC, as whole microseconds since the Unix epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Moment(pub i64);

impl Moment {
    pub fn from_secs(secs: i64, micros: u32) -> Self {
        Moment(secs * MICROS + i64::from(micros))
    }

    /// The whole seconds, rounded down.
    fn secs(self) -> i64 {
        self.0.div_euclid(MICROS)
    }

    fn micros(self) -> u32 {
        self.0.rem_euclid(MICROS) as u32
    }

    /// `datetime.isoformat()` of the UTC moment.
    pub fn isoformat(self) -> String {
        iso_utc(self.secs(), self.micros())
    }

    pub fn now() -> Self {
        let elapsed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_micros() as i64);
        Moment(elapsed)
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_part = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_part + 2) / 5 + 1;
    let month = if month_part < 10 {
        month_part + 3
    } else {
        month_part - 9
    };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        _ => 28,
    }
}

/// A parsed ISO 8601 text.
#[derive(Clone, Copy, Debug)]
struct Parsed {
    /// The moment in UTC. A text with no offset counts as UTC.
    utc: Moment,
    /// The wall clock fields as microseconds since the epoch, as if they were UTC. Python `datetime` arithmetic keeps
    /// the fields of the text, so the local day comes from them.
    wall: i64,
}

fn digits(text: &[u8], start: usize, count: usize) -> Option<i64> {
    let part = text.get(start..start + count)?;
    if !part.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(part).ok()?.parse().ok()
}

/// `datetime.fromisoformat` for the forms that Refract and its tests write: a date as `YYYY-MM-DD` or `YYYYMMDD`,
/// then optionally one separator character and a time with an optional fraction and an optional offset.
fn parse_iso(raw: &str) -> Option<Parsed> {
    let text = raw.as_bytes();
    let (year, month, day, mut index) = if text.get(4) == Some(&b'-') {
        if text.get(7) != Some(&b'-') {
            return None;
        }
        (
            digits(text, 0, 4)?,
            digits(text, 5, 2)?,
            digits(text, 8, 2)?,
            10,
        )
    } else {
        (
            digits(text, 0, 4)?,
            digits(text, 4, 2)?,
            digits(text, 6, 2)?,
            8,
        )
    };
    if year < 1 || !(1..=12).contains(&month) || !(1..=days_in_month(year, month)).contains(&day) {
        return None;
    }
    let (mut hour, mut minute, mut second, mut micros) = (0, 0, 0, 0);
    let mut offset_s = None;
    if index < text.len() {
        // One separator character, which can be several bytes of UTF-8.
        index += raw[index..].chars().next()?.len_utf8();
        let extended = text.get(index + 2) == Some(&b':');
        hour = digits(text, index, 2)?;
        index += 2;
        let step = usize::from(extended);
        if index < text.len() && text[index] != b'+' && text[index] != b'-' && text[index] != b'Z' {
            index += step;
            minute = digits(text, index, 2)?;
            index += 2;
            if index < text.len()
                && text[index] != b'+'
                && text[index] != b'-'
                && text[index] != b'Z'
            {
                index += step;
                second = digits(text, index, 2)?;
                index += 2;
                if matches!(text.get(index), Some(b'.' | b',')) {
                    index += 1;
                    let start = index;
                    while text.get(index).is_some_and(u8::is_ascii_digit) {
                        index += 1;
                    }
                    if index == start {
                        return None;
                    }
                    let mut fraction: String = raw[start..index].chars().take(6).collect();
                    while fraction.len() < 6 {
                        fraction.push('0');
                    }
                    micros = fraction.parse().ok()?;
                }
            }
        }
        if index < text.len() {
            if text[index] == b'Z' && index + 1 == text.len() {
                offset_s = Some(0);
            } else if text[index] == b'+' || text[index] == b'-' {
                let sign = if text[index] == b'-' { -1 } else { 1 };
                index += 1;
                let offset_hour = digits(text, index, 2)?;
                index += 2;
                let mut offset_minute = 0;
                let mut offset_second = 0;
                if index < text.len() {
                    if text[index] == b':' {
                        index += 1;
                    }
                    offset_minute = digits(text, index, 2)?;
                    index += 2;
                    if index < text.len() {
                        if text[index] == b':' {
                            index += 1;
                        }
                        offset_second = digits(text, index, 2)?;
                        index += 2;
                    }
                }
                if index != text.len()
                    || offset_hour > 23
                    || offset_minute > 59
                    || offset_second > 59
                {
                    return None;
                }
                offset_s = Some(sign * (offset_hour * 3600 + offset_minute * 60 + offset_second));
            } else {
                return None;
            }
        }
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let wall = (days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second)
        * MICROS
        + micros;
    Some(Parsed {
        utc: Moment(wall - offset_s.unwrap_or(0) * MICROS),
        wall,
    })
}

fn parse_utc(raw: Option<&str>) -> Option<Moment> {
    parse_iso(raw.filter(|raw| !raw.is_empty())?).map(|parsed| parsed.utc)
}

fn bucket_start_s(epoch_s: i64, bucket_s: i64, offset_s: i64) -> i64 {
    (epoch_s + offset_s).div_euclid(bucket_s) * bucket_s - offset_s
}

fn bucket_starts(start: Moment, end: Moment, bucket_s: i64, offset_s: i64) -> Vec<i64> {
    let end_s = end.secs();
    let end_us = end.micros();
    let mut current = bucket_start_s(start.secs(), bucket_s, offset_s);
    let mut starts = Vec::new();
    while current < end_s || (current == end_s && end_us > 0) {
        starts.push(current);
        current += bucket_s;
    }
    starts
}

struct Window {
    start: Moment,
    end: Moment,
    first_bucket_s: i64,
    bucket_s: i64,
    offset_s: i64,
}

impl Window {
    fn index(&self, timestamp: Option<Moment>) -> Option<usize> {
        let timestamp = timestamp.filter(|moment| self.start <= *moment && *moment < self.end)?;
        let edge = bucket_start_s(timestamp.secs(), self.bucket_s, self.offset_s);
        usize::try_from((edge - self.first_bucket_s) / self.bucket_s).ok()
    }
}

// ---- helpers -----------------------------------------------------------------------------------------------------

/// Drop a leading provider prefix (`provider/model` becomes `model`).
fn strip_provider_prefix(raw: &str) -> &str {
    let tail = raw.rsplit('/').next().unwrap_or("");
    if tail.is_empty() { raw } else { tail }
}

fn uncached_input(backend: &str, raw_input: i64, cache_read: i64, cache_write: i64) -> i64 {
    let (read, write) = input_includes_cache(backend);
    let included = if read { cache_read } else { 0 } + if write { cache_write } else { 0 };
    (raw_input - included).max(0)
}

fn terminal_states() -> Vec<String> {
    let mut states: Vec<String> = TERMINAL_STATES
        .iter()
        .map(|state| state.as_str().to_owned())
        .collect();
    states.sort();
    states
}

const ROWS_PREFIX: &str = "SELECT job_id, finished_at, profile, agent, state, failure_kind, \
 target, model, duration_ms, tok_input, tok_output, tok_cache_read, tok_cache_write, \
 backend, attempt_count, fallback_count, owner \
 FROM ( \
 SELECT j.id AS job_id, COALESCE(j.finished_at, j.updated_at) AS finished_at, \
 j.profile, j.agent, j.state, j.failure_kind, \
 COALESCE(a.target, '') AS target, a.model AS model, \
 SUM(a.duration_ms) AS duration_ms, SUM(a.tok_input) AS tok_input, \
 SUM(a.tok_output) AS tok_output, SUM(a.tok_cache_read) AS tok_cache_read, \
 SUM(a.tok_cache_write) AS tok_cache_write, \
 COALESCE(a.backend, '') AS backend, COUNT(a.id) AS attempt_count, \
 SUM(CASE WHEN a.reason='fallback' THEN 1 ELSE 0 END) AS fallback_count, \
 MAX(a.seq) AS _max_seq, j.owner AS owner \
 FROM jobs j LEFT JOIN attempts a ON a.job_id=j.id \
 WHERE j.state IN (";
const ROWS_SUFFIX: &str = ") AND COALESCE(j.finished_at, j.updated_at) >= ? \
 GROUP BY j.id \
 ) ORDER BY finished_at, job_id";
const ATTEMPT_ROWS: &str = "SELECT a.reason, a.backend, a.model, a.started_at, a.finished_at, a.duration_ms, \
 a.tok_input, a.tok_output, a.tok_cache_read, a.tok_cache_write, \
 COALESCE(p.root, '') AS project_root, COALESCE(a.target, '') AS target, a.new_session \
 FROM attempts a \
 LEFT JOIN jobs j ON j.id = a.job_id \
 LEFT JOIN projects p ON p.id = j.project_id \
 WHERE ((a.started_at >= ? AND a.started_at < ?) \
 OR (a.finished_at >= ? AND a.finished_at < ?)) \
 AND COALESCE(j.owner, 'daemon') != 'host'";

fn project_duration_key(project_root: &str, repos: Option<&RepoMap>) -> String {
    if project_root.is_empty() {
        return "unknown".to_owned();
    }
    let Some(info) = repos.and_then(|repos| repos.lookup(project_root)) else {
        return project_root.to_owned();
    };
    if info.removed || info.repo_root == REMOVED_WORKTREES_GROUP {
        return REMOVED_WORKTREES_GROUP.to_owned();
    }
    if info.repo_root.is_empty() {
        project_root.to_owned()
    } else {
        info.repo_root
    }
}

fn count(map: &mut IndexMap<String, i64>, key: &str) {
    *map.entry(key.to_owned()).or_insert(0) += 1;
}

fn counts_json(map: &IndexMap<String, i64>) -> Value {
    Value::Object(
        map.iter()
            .map(|(key, value)| (key.clone(), json!(value)))
            .collect(),
    )
}

/// An integer cell, or 0 when it is null.
fn number(row: &Row, key: &str) -> i64 {
    int_of(row, key).unwrap_or(0)
}

/// The Python `row[key] or default` of a text cell.
fn text_or<'a>(row: &'a Row, key: &str, default: &'a str) -> &'a str {
    let text = text_of(row, key);
    if text.is_empty() { default } else { text }
}

// ---- series ------------------------------------------------------------------------------------------------------

fn build_series(
    records: &[Row],
    attempts: &[Row],
    window_start: Moment,
    end: Moment,
    days: i64,
    tz_offset_minutes: i64,
    repos: Option<&RepoMap>,
) -> (i64, Vec<Value>) {
    let bucket_s = bucket_seconds(days);
    let offset_s = tz_offset_minutes * 60;
    let starts = bucket_starts(window_start, end, bucket_s, offset_s);
    let window = Window {
        start: window_start,
        end,
        first_bucket_s: starts[0],
        bucket_s,
        offset_s,
    };
    let size = starts.len();
    let mut jobs_by_state: Vec<IndexMap<String, i64>> = vec![IndexMap::new(); size];
    let mut target_outcomes: Vec<IndexMap<String, [i64; 2]>> = vec![IndexMap::new(); size];
    let mut project_durations: Vec<IndexMap<String, [i64; 2]>> = vec![IndexMap::new(); size];
    let mut model_tokens: Vec<IndexMap<String, [i64; 3]>> = vec![IndexMap::new(); size];
    let mut reasons: Vec<IndexMap<String, i64>> = vec![IndexMap::new(); size];
    let mut new_by_target: Vec<IndexMap<String, i64>> = vec![IndexMap::new(); size];
    let mut new_unknown = vec![0_i64; size];

    for row in records {
        let Some(index) = window.index(parse_utc(row.get("finished_at").and_then(Value::as_str)))
        else {
            continue;
        };
        let state = text_of(row, "state");
        count(&mut jobs_by_state[index], state);
        if state == "succeeded" || state == "failed" {
            let outcome = target_outcomes[index]
                .entry(text_or(row, "target", "unknown").to_owned())
                .or_insert([0, 0]);
            if state == "succeeded" {
                outcome[0] += 1;
            }
            outcome[1] += 1;
        }
    }

    for row in attempts {
        let reason = text_of(row, "reason");
        let target = text_of(row, "target");
        let started = parse_utc(row.get("started_at").and_then(Value::as_str));
        if let Some(index) = window.index(started) {
            count(&mut reasons[index], reason);
            match int_of(row, "new_session") {
                None => new_unknown[index] += 1,
                Some(1) => count(&mut new_by_target[index], target),
                Some(_) => {}
            }
        }
        let finished = parse_utc(row.get("finished_at").and_then(Value::as_str));
        let Some(index) = window.index(finished) else {
            continue;
        };
        if let Some(duration) = int_of(row, "duration_ms") {
            let key = project_duration_key(text_of(row, "project_root"), repos);
            let accumulator = project_durations[index].entry(key).or_insert([0, 0]);
            accumulator[0] += duration;
            accumulator[1] += 1;
        }
        let has_tokens = [
            "tok_input",
            "tok_output",
            "tok_cache_read",
            "tok_cache_write",
        ]
        .iter()
        .any(|key| int_of(row, key).is_some());
        if has_tokens {
            let raw_input = number(row, "tok_input");
            let output = number(row, "tok_output");
            let cache_read = number(row, "tok_cache_read");
            let cache_write = number(row, "tok_cache_write");
            let uncached =
                uncached_input(text_of(row, "backend"), raw_input, cache_read, cache_write);
            let total = uncached + cache_read + cache_write + output;
            let model = strip_provider_prefix(text_of(row, "model"));
            let key = if model.is_empty() {
                "unassigned"
            } else {
                model
            };
            let accumulator = model_tokens[index]
                .entry(key.to_owned())
                .or_insert([0, 0, 0]);
            accumulator[0] += total;
            accumulator[1] += uncached;
            accumulator[2] += cache_read;
        }
    }

    let series = starts
        .iter()
        .enumerate()
        .map(|(index, start_s)| {
            let success_rate: Map<String, Value> = target_outcomes[index]
                .iter()
                .map(|(key, [ok, total])| (key.clone(), json!(*ok as f64 / *total as f64)))
                .collect();
            let mean_duration: Map<String, Value> = project_durations[index]
                .iter()
                .map(|(key, [total, samples])| {
                    (key.clone(), json!(*total as f64 / *samples as f64))
                })
                .collect();
            let tokens: Map<String, Value> = model_tokens[index]
                .iter()
                .map(|(key, [total, uncached, cache_read])| {
                    let denominator = uncached + cache_read;
                    let ratio = if denominator != 0 {
                        json!(*cache_read as f64 / denominator as f64)
                    } else {
                        Value::Null
                    };
                    (
                        key.clone(),
                        json!({"total": total, "cache_hit_ratio": ratio}),
                    )
                })
                .collect();
            json!({
                "start_s": start_s,
                "jobs_finished_by_state": counts_json(&jobs_by_state[index]),
                "success_rate_by_target": success_rate,
                "mean_attempt_duration_ms_by_project": mean_duration,
                "tokens_by_model": tokens,
                "attempts_by_reason": counts_json(&reasons[index]),
                "new_sessions_by_target": counts_json(&new_by_target[index]),
                "new_sessions_unknown": new_unknown[index],
            })
        })
        .collect();
    (bucket_s, series)
}

/// Count attempts started in `[start, end)` that opened a new backend session. A NULL row is unknown.
fn new_sessions(rows: &[Row], repos: Option<&RepoMap>) -> Value {
    let (mut total, mut unknown) = (0_i64, 0_i64);
    let mut by_target: BTreeMap<(String, String), i64> = BTreeMap::new();
    let mut by_agent: IndexMap<String, i64> = IndexMap::new();
    let mut by_project: IndexMap<String, i64> = IndexMap::new();
    for row in rows {
        if int_of(row, "new_session").is_none() {
            unknown += 1;
            continue;
        }
        total += 1;
        let key = (
            text_of(row, "target").to_owned(),
            text_of(row, "backend").to_owned(),
        );
        *by_target.entry(key).or_insert(0) += 1;
        count(&mut by_agent, text_of(row, "agent"));
        count(
            &mut by_project,
            &project_duration_key(text_of(row, "project_root"), repos),
        );
    }
    let mut ordered: Vec<_> = by_target.into_iter().collect();
    ordered.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    json!({
        "total": total,
        "unknown_attempts": unknown,
        "by_target": ordered.iter().map(|((target, backend), sessions)| {
            json!({"target": target, "backend": backend, "sessions": sessions})
        }).collect::<Vec<_>>(),
        "by_agent": counts_json(&by_agent),
        "by_project": counts_json(&by_project),
    })
}

// ---- stats -------------------------------------------------------------------------------------------------------

#[derive(Default, Clone)]
struct Tokens {
    input: i64,
    uncached_input: i64,
    output: i64,
    cache_read: i64,
    cache_write: i64,
    jobs: i64,
}

impl Tokens {
    fn add(&mut self, values: &Tokens) {
        self.input += values.input;
        self.uncached_input += values.uncached_input;
        self.output += values.output;
        self.cache_read += values.cache_read;
        self.cache_write += values.cache_write;
        self.jobs += 1;
    }

    fn json(&self) -> Value {
        let denominator = self.uncached_input + self.cache_read;
        let ratio = if denominator != 0 {
            self.cache_read as f64 / denominator as f64
        } else {
            0.0
        };
        json!({
            "input": self.input, "uncached_input": self.uncached_input, "output": self.output,
            "cache_read": self.cache_read, "cache_write": self.cache_write, "jobs": self.jobs,
            "cache_hit_ratio": ratio,
        })
    }
}

fn tokens_map(map: &IndexMap<String, Tokens>) -> Value {
    Value::Object(
        map.iter()
            .map(|(key, item)| (key.clone(), item.json()))
            .collect(),
    )
}

struct Rows {
    records: Vec<Row>,
    by_reason: IndexMap<String, i64>,
    attempts: Vec<Row>,
    new_sessions: Vec<Row>,
}

/// Aggregate retained jobs for one rolling window that ends at `now` (the current time when None).
pub async fn get_stats(
    database: &Database,
    days: i64,
    tz_offset_minutes: i64,
    now: Option<Moment>,
    repos: Option<&RepoMap>,
) -> Result<Value, StatsError> {
    if !VALID_DAYS.contains(&days) {
        return Err(StatsError::Invalid(
            "days must be one of 1, 7, 30, or 365".to_owned(),
        ));
    }
    if !(-1440..=1440).contains(&tz_offset_minutes) {
        return Err(StatsError::Invalid(
            "tz_offset_minutes must be an integer between -1440 and 1440".to_owned(),
        ));
    }
    let end = now.unwrap_or_else(Moment::now);
    let start = Moment(end.0 - days * 86_400 * MICROS);
    let (start_text, end_text) = (start.isoformat(), end.isoformat());
    // The attempt query compares dates as text, a day wider than the window on each side.
    let sql_start = iso_utc(start.secs() - 86_400, 0)[..10].to_owned();
    let sql_end = iso_utc(end.secs() + 2 * 86_400, 0)[..10].to_owned();
    let terminal = terminal_states();
    let rows = crate::store::read(database, move |connection| {
        let placeholders = vec!["?"; terminal.len()].join(",");
        let sql = format!("{ROWS_PREFIX}{placeholders}{ROWS_SUFFIX}");
        let mut parameters: Vec<&str> = terminal.iter().map(String::as_str).collect();
        parameters.push(&start_text);
        let records = query_rows(connection, &sql, rusqlite::params_from_iter(parameters))?;
        let by_reason = attempt_rows::counts_by_reason(connection, &start_text)?;
        let attempts = query_rows(
            connection,
            ATTEMPT_ROWS,
            [&sql_start, &sql_end, &sql_start, &sql_end],
        )?;
        let new_sessions = attempt_rows::new_session_rows(connection, &start_text, &end_text)?;
        Ok(Rows {
            records,
            by_reason,
            attempts,
            new_sessions,
        })
    })
    .await?;
    aggregate(rows, days, tz_offset_minutes, start, end, repos)
}

fn aggregate(
    rows: Rows,
    days: i64,
    tz_offset_minutes: i64,
    start: Moment,
    end: Moment,
    repos: Option<&RepoMap>,
) -> Result<Value, StatsError> {
    let mut by_agent: IndexMap<String, IndexMap<String, i64>> = IndexMap::new();
    let mut by_state: IndexMap<String, i64> = IndexMap::new();
    let mut breakdown: BTreeMap<(String, String, String, String), i64> = BTreeMap::new();
    let mut daily: BTreeMap<String, [i64; 2]> = BTreeMap::new();
    let (mut skipped, mut retries) = (0_i64, 0_i64);
    let (mut unknown_attempts, mut unknown_skipped_targets) = (0_i64, 0_i64);
    let (mut total_duration, mut succeeded, mut failures) = (0_i64, 0_i64, 0_i64);
    let mut by_backend: IndexMap<String, Tokens> = IndexMap::new();
    let mut by_model: IndexMap<String, Tokens> = IndexMap::new();
    let mut by_target: IndexMap<String, Tokens> = IndexMap::new();
    let mut total_tokens = Tokens::default();

    for row in &rows.records {
        let state = text_of(row, "state");
        let agent = text_of(row, "agent");
        count(by_agent.entry(agent.to_owned()).or_default(), state);
        count(&mut by_state, state);
        let key = (
            text_or(row, "profile", "unknown").to_owned(),
            agent.to_owned(),
            text_or(row, "target", "unknown").to_owned(),
            state.to_owned(),
        );
        *breakdown.entry(key).or_insert(0) += 1;
        total_duration += number(row, "duration_ms");
        if state == "succeeded" {
            succeeded += 1;
        } else if state == "failed" {
            failures += 1;
        }
        let finished_at = text_of(row, "finished_at");
        let Some(parsed) = parse_iso(finished_at) else {
            return Err(StatsError::Invalid(format!(
                "Invalid isoformat string: {}",
                repr_str(finished_at)
            )));
        };
        let local = parsed.wall.div_euclid(MICROS) + tz_offset_minutes * 60;
        let (year, month, day) = civil_from_days(local.div_euclid(86_400));
        let day_key = format!("{year:04}-{month:02}-{day:02}");
        if state == "succeeded" || state == "failed" {
            let entry = daily.entry(day_key).or_insert([0, 0]);
            entry[usize::from(state == "failed")] += 1;
        }
        if text_of(row, "owner") == "host" {
            // A host job counts as a job. It has no routing, failover, or token data.
            continue;
        }
        if state == "succeeded" {
            if number(row, "attempt_count") == 0 {
                unknown_skipped_targets += 1;
                unknown_attempts += 1;
            } else {
                skipped += i64::from(number(row, "fallback_count") > 0);
                retries += i64::from(number(row, "attempt_count") > 1);
            }
        }
        let raw_input = number(row, "tok_input");
        let cache_read = number(row, "tok_cache_read");
        let cache_write = number(row, "tok_cache_write");
        let values = Tokens {
            input: raw_input,
            uncached_input: uncached_input(
                text_of(row, "backend"),
                raw_input,
                cache_read,
                cache_write,
            ),
            output: number(row, "tok_output"),
            cache_read,
            cache_write,
            jobs: 0,
        };
        let model = strip_provider_prefix(text_of(row, "model"));
        let label = if model.is_empty() {
            "unassigned"
        } else {
            model
        };
        by_backend
            .entry(text_or(row, "backend", "unassigned").to_owned())
            .or_default()
            .add(&values);
        by_model.entry(label.to_owned()).or_default().add(&values);
        by_target
            .entry(text_or(row, "target", "unassigned").to_owned())
            .or_default()
            .add(&values);
        total_tokens.add(&values);
    }

    let (bucket_s, series) = build_series(
        &rows.records,
        &rows.attempts,
        start,
        end,
        days,
        tz_offset_minutes,
        repos,
    );
    let new_sessions = new_sessions(&rows.new_sessions, repos);
    let by_agent_json: Map<String, Value> = by_agent
        .iter()
        .map(|(agent, states)| (agent.clone(), counts_json(states)))
        .collect();
    let success_rate = if succeeded + failures != 0 {
        succeeded as f64 / (succeeded + failures) as f64
    } else {
        0.0
    };
    let daily_json: Map<String, Value> = daily
        .iter()
        .map(|(day, [done, failed])| (day.clone(), json!({"succeeded": done, "failed": failed})))
        .collect();
    Ok(json!({
        "days": days,
        "bucket_s": bucket_s,
        "series": series,
        "work_delegated": {
            "by_agent": by_agent_json,
            "by_state": counts_json(&by_state),
            "breakdown": breakdown.iter().map(|((profile, agent, target, state), jobs)| {
                json!({"profile": profile, "agent": agent, "target": target, "state": state, "jobs": jobs})
            }).collect::<Vec<_>>(),
            "worker_hours": total_duration as f64 / 3_600_000.0,
            "success_rate": success_rate,
            "daily": daily_json,
        },
        "failover_saves": {
            "skipped_targets": skipped, "retries": retries,
            "attempts_by_reason": counts_json(&rows.by_reason),
            "unknown_skipped_targets": unknown_skipped_targets,
            "unknown_attempts": unknown_attempts,
        },
        "new_sessions": new_sessions,
        "tokens": {
            "total": total_tokens.json(),
            "by_backend": tokens_map(&by_backend),
            "by_model": tokens_map(&by_model),
            "by_target": tokens_map(&by_target),
        },
    }))
}

// ---- route -------------------------------------------------------------------------------------------------------

async fn stats(state: DashboardState, request: Req) -> Response {
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let days = match request.query("days") {
        None => 7,
        Some(text) => match python_int(&text) {
            Some(days) => days,
            None => {
                return api_error(
                    "days must be one of 1, 7, 30, or 365",
                    400,
                    "invalid_request",
                );
            }
        },
    };
    let offset = match request.query("tz_offset_minutes") {
        None => 0,
        Some(text) => match python_int(&text) {
            Some(offset) => offset,
            None => {
                return api_error(
                    "tz_offset_minutes must be an integer",
                    400,
                    "invalid_request",
                );
            }
        },
    };
    match get_stats(&runtime.database, days, offset, None, Some(&state.repos)).await {
        Ok(stats) => api_json_response(&stats),
        Err(StatsError::Invalid(message)) => api_error(&message, 400, "invalid_request"),
        Err(StatsError::Store(failure)) => store_failure(&failure),
    }
}

pub fn stats_routes(state: &DashboardState) -> Router {
    Router::new().route(
        "/dashboard/api/stats",
        dashboard_route(state, true, vec![("GET", handler(stats))]),
    )
}

#[cfg(test)]
mod tests {
    use rusqlite::params_from_iter;
    use serde_json::json;

    use super::*;
    use crate::api::http::repos::WorktreeEntry;
    use crate::api::http::test_fixture::{Fixture, assert_error, json_of};
    use crate::runtime::test_support::{ClosureDrivers, Harness};

    type Param = rusqlite::types::Value;

    /// A value of a seed statement.
    trait Bind {
        fn bind(&self) -> Param;
    }

    impl Bind for &str {
        fn bind(&self) -> Param {
            Param::Text((*self).to_owned())
        }
    }

    impl Bind for String {
        fn bind(&self) -> Param {
            Param::Text(self.clone())
        }
    }

    impl Bind for i64 {
        fn bind(&self) -> Param {
            Param::Integer(*self)
        }
    }

    impl Bind for i32 {
        fn bind(&self) -> Param {
            Param::Integer(i64::from(*self))
        }
    }

    impl Bind for Option<i64> {
        fn bind(&self) -> Param {
            self.map_or(Param::Null, Param::Integer)
        }
    }

    impl Bind for Option<&str> {
        fn bind(&self) -> Param {
            self.map_or(Param::Null, |text| Param::Text(text.to_owned()))
        }
    }

    macro_rules! params {
        ($($value:expr),* $(,)?) => { vec![$(Bind::bind(&$value)),*] };
    }

    async fn exec(database: &Database, sql: &str, parameters: Vec<Param>) {
        let sql = sql.to_owned();
        database
            .write(move |tx| {
                tx.execute(&sql, params_from_iter(parameters.iter()))
                    .map(|_| ())
            })
            .await
            .unwrap();
    }

    /// A database of schema 12 with the project "p" at "/p", as the Python tests make it.
    async fn empty_db() -> Harness {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        exec(
            &harness.runtime.database,
            "INSERT INTO projects(id, root, created_at) VALUES ('p', '/p', 'now')",
            params![],
        )
        .await;
        harness
    }

    fn db(harness: &Harness) -> &Database {
        &harness.runtime.database
    }

    /// One terminal job and its attempt rows, as the first Python fixture writes them.
    #[derive(Clone)]
    struct Metric<'a> {
        id: &'a str,
        finished: &'a str,
        agent: &'a str,
        target: &'a str,
        backend: &'a str,
        model: &'a str,
        state: &'a str,
        duration: Option<i64>,
        tokens: [Option<i64>; 4],
        attempts: Option<i64>,
        skipped: i64,
        retry_of: &'a str,
        profile: &'a str,
    }

    impl Default for Metric<'_> {
        fn default() -> Self {
            Metric {
                id: "",
                finished: "2026-01-02T00:30:00+00:00",
                agent: "worker",
                target: "a",
                backend: "codex",
                model: "m",
                state: "succeeded",
                duration: None,
                tokens: [None; 4],
                attempts: Some(1),
                skipped: 0,
                retry_of: "",
                profile: "",
            }
        }
    }

    fn tokens(input: i64, output: i64, cache_read: i64, cache_write: i64) -> [Option<i64>; 4] {
        [
            Some(input),
            Some(output),
            Some(cache_read),
            Some(cache_write),
        ]
    }

    async fn add_job(harness: &Harness, row: Metric<'_>) {
        exec(
            db(harness),
            "INSERT INTO jobs(id, project_id, agent, profile, session, from_job, state, failure_kind, plan_json, \
             created_at, finished_at, updated_at) VALUES (?, 'p', ?, ?, 's', ?, ?, NULL, '{}', ?, ?, ?)",
            params![row.id, row.agent, row.profile, row.retry_of, row.state, row.finished, row.finished, row.finished],
        )
        .await;
        let count = row.attempts.unwrap_or(0);
        for seq in 1..=count {
            let last = seq == count;
            let reason = if last && row.skipped != 0 {
                "fallback"
            } else if seq == 1 {
                "initial"
            } else {
                "retry"
            };
            let totals: [Option<i64>; 5] = if last {
                [
                    row.duration,
                    row.tokens[0],
                    row.tokens[1],
                    row.tokens[2],
                    row.tokens[3],
                ]
            } else {
                [None; 5]
            };
            exec(
                db(harness),
                "INSERT INTO attempts(job_id, seq, reason, target, backend, model, state, started_at, duration_ms, \
                 tok_input, tok_output, tok_cache_read, tok_cache_write) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    row.id, seq, reason, row.target, row.backend, row.model,
                    if last { row.state } else { "failed" }, row.finished,
                    totals[0], totals[1], totals[2], totals[3], totals[4]
                ],
            )
            .await;
        }
    }

    /// The three jobs of the "metrics_db" fixture.
    async fn metrics_db() -> Harness {
        let harness = empty_db().await;
        add_job(
            &harness,
            Metric {
                id: "bad",
                finished: "2026-01-01T23:30:00+00:00",
                target: "a",
                backend: "claude",
                model: "priced",
                state: "failed",
                duration: Some(3_600_000),
                tokens: tokens(100, 20, 0, 0),
                ..Metric::default()
            },
        )
        .await;
        add_job(
            &harness,
            Metric {
                id: "ok",
                target: "a",
                backend: "codex",
                model: "priced",
                duration: Some(1_800_000),
                tokens: tokens(100, 10, 40, 5),
                attempts: Some(2),
                skipped: 1,
                retry_of: "bad",
                ..Metric::default()
            },
        )
        .await;
        add_job(
            &harness,
            Metric {
                id: "other",
                agent: "review",
                target: "",
                backend: "pi",
                model: "unpriced",
                duration: Some(600_000),
                tokens: tokens(50, 5, 10, 0),
                attempts: None,
                ..Metric::default()
            },
        )
        .await;
        harness
    }

    fn moment(text: &str) -> Moment {
        parse_utc(Some(text)).unwrap_or_else(|| panic!("a time: {text}"))
    }

    async fn stats(harness: &Harness, days: i64, offset: i64, now: &str) -> Value {
        get_stats(db(harness), days, offset, Some(moment(now)), None)
            .await
            .unwrap()
    }

    fn invalid(error: StatsError) -> String {
        match error {
            StatsError::Invalid(message) => message,
            StatsError::Store(failure) => panic!("a store failure: {failure:?}"),
        }
    }

    fn close(value: &Value, expected: f64) {
        let actual = value
            .as_f64()
            .unwrap_or_else(|| panic!("a number: {value}"));
        assert!(
            (actual - expected).abs() < 1e-9,
            "{actual} is not {expected}"
        );
    }

    fn bucket<'a>(result: &'a Value, start: &str) -> &'a Value {
        let start_s = moment(start).secs();
        result["series"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["start_s"] == start_s)
            .unwrap_or_else(|| panic!("no bucket at {start}"))
    }

    const NOW: &str = "2026-01-03T00:00:00+00:00";

    // ---- totals ----------------------------------------------------------------------------------------------

    #[tokio::test]
    async fn stats_aggregate_work_failover_and_tokens_and_normalize_codex() {
        let harness = metrics_db().await;
        let result = stats(&harness, 7, 0, NOW).await;
        let work = &result["work_delegated"];
        assert_eq!(
            work["by_agent"],
            json!({"worker": {"failed": 1, "succeeded": 1}, "review": {"succeeded": 1}})
        );
        assert_eq!(work["by_state"], json!({"failed": 1, "succeeded": 2}));
        close(&work["worker_hours"], 1.5);
        close(&work["success_rate"], 2.0 / 3.0);
        assert_eq!(
            result["failover_saves"],
            json!({
                "skipped_targets": 1, "retries": 1, "unknown_skipped_targets": 1, "unknown_attempts": 1,
                "attempts_by_reason": {"fallback": 1, "initial": 2},
            })
        );
        let codex = &result["tokens"]["by_backend"]["codex"];
        assert_eq!(
            (
                &codex["uncached_input"],
                &codex["cache_read"],
                &codex["cache_hit_ratio"]
            ),
            (&json!(60), &json!(40), &json!(0.4))
        );
        assert!(result["tokens"]["by_target"].get("unassigned").is_some());
        assert!(result.get("estimated_cost").is_none() && result.get("currency").is_none());
    }

    #[tokio::test]
    async fn stats_normalize_backend_input_with_cache_components() {
        let harness = metrics_db().await;
        for (id, backend, input, read, write) in [
            ("claude-cache", "claude", 150, 20, 30),
            ("pi-cache", "pi", 105, 10, 5),
            ("agy-cache", "agy", 50, 10, 5),
        ] {
            add_job(
                &harness,
                Metric {
                    id,
                    agent: "review",
                    backend,
                    model: "unpriced",
                    duration: Some(0),
                    tokens: tokens(input, 0, read, write),
                    ..Metric::default()
                },
            )
            .await;
        }
        let result = stats(&harness, 7, 0, NOW).await;
        let by_backend = &result["tokens"]["by_backend"];
        let pair = |name: &str| {
            (
                by_backend[name]["input"].as_i64(),
                by_backend[name]["uncached_input"].as_i64(),
            )
        };
        assert_eq!(pair("claude"), (Some(250), Some(200)));
        // The job "other" has no attempts and adds nothing to pi.
        assert_eq!(pair("pi"), (Some(105), Some(90)));
        assert_eq!(pair("agy"), (Some(50), Some(50)));
        assert_eq!(pair("codex"), (Some(100), Some(60)));
    }

    #[tokio::test]
    async fn daily_buckets_follow_the_time_zone_offset() {
        let harness = metrics_db().await;
        let daily = |offset: i64| {
            let harness = &harness;
            async move { stats(harness, 7, offset, NOW).await["work_delegated"]["daily"].clone() }
        };
        assert_eq!(
            daily(0).await,
            json!({"2026-01-01": {"succeeded": 0, "failed": 1}, "2026-01-02": {"succeeded": 2, "failed": 0}})
        );
        assert_eq!(
            daily(120).await,
            json!({"2026-01-02": {"succeeded": 2, "failed": 1}})
        );
        assert_eq!(
            daily(-60).await,
            json!({"2026-01-01": {"succeeded": 2, "failed": 1}})
        );
    }

    #[tokio::test]
    async fn a_retry_after_a_failed_job_outside_the_window_is_a_failover_save() {
        let harness = empty_db().await;
        add_job(
            &harness,
            Metric {
                id: "old-failure",
                finished: "2025-12-30T00:00:00+00:00",
                backend: "codex",
                model: "priced",
                state: "failed",
                duration: Some(0),
                tokens: tokens(0, 0, 0, 0),
                ..Metric::default()
            },
        )
        .await;
        add_job(
            &harness,
            Metric {
                id: "recent-retry",
                finished: "2026-01-02T00:00:00+00:00",
                model: "priced",
                duration: Some(0),
                tokens: tokens(0, 0, 0, 0),
                retry_of: "old-failure",
                ..Metric::default()
            },
        )
        .await;
        let result = stats(&harness, 1, 0, "2026-01-02T12:00:00+00:00").await;
        assert!(
            result["failover_saves"]
                .get("retries_after_failure")
                .is_none()
        );
        assert_eq!(
            result["failover_saves"]["attempts_by_reason"],
            json!({"initial": 1})
        );
    }

    #[tokio::test]
    async fn an_offset_outside_the_range_is_rejected() {
        let harness = metrics_db().await;
        for offset in [999_999_999_999, 1441, -1441] {
            let error = get_stats(db(&harness), 7, offset, None, None)
                .await
                .unwrap_err();
            assert_eq!(
                invalid(error),
                "tz_offset_minutes must be an integer between -1440 and 1440"
            );
        }
        for offset in [1440, -1440] {
            assert!(
                get_stats(db(&harness), 7, offset, Some(moment(NOW)), None)
                    .await
                    .is_ok()
            );
        }
    }

    #[tokio::test]
    async fn unsupported_days_are_rejected() {
        let harness = metrics_db().await;
        for days in [2, 0, 366, -1] {
            let error = get_stats(db(&harness), days, 0, None, None)
                .await
                .unwrap_err();
            assert_eq!(invalid(error), "days must be one of 1, 7, 30, or 365");
        }
    }

    #[tokio::test]
    async fn the_window_includes_a_microsecond_inside_and_excludes_one_outside() {
        let harness = empty_db().await;
        for (id, finished) in [
            ("inside", "2026-01-03T12:00:00.000001+00:00"),
            ("outside", "2026-01-03T11:59:59.999999+00:00"),
        ] {
            add_job(
                &harness,
                Metric {
                    id,
                    finished,
                    agent: "workflow",
                    target: "t",
                    model: "model",
                    ..Metric::default()
                },
            )
            .await;
        }
        let result = stats(&harness, 7, 0, "2026-01-10T12:00:00+00:00").await;
        assert_eq!(
            result["work_delegated"]["by_state"],
            json!({"succeeded": 1})
        );
    }

    #[tokio::test]
    async fn no_success_or_failure_gives_a_zero_success_rate() {
        let harness = empty_db().await;
        for (id, state) in [("cancelled", "cancelled"), ("interrupted", "interrupted")] {
            add_job(
                &harness,
                Metric {
                    id,
                    state,
                    agent: "workflow",
                    target: "t",
                    model: "model",
                    ..Metric::default()
                },
            )
            .await;
        }
        let result = stats(&harness, 7, 0, NOW).await;
        assert_eq!(result["work_delegated"]["success_rate"], json!(0.0));
        assert_eq!(result["work_delegated"]["daily"], json!({}));
    }

    #[tokio::test]
    async fn provider_prefixed_models_merge_in_tokens() {
        let harness = empty_db().await;
        for (index, model) in ["gpt-6-luna", "openai-codex/gpt-6-luna"].iter().enumerate() {
            add_job(
                &harness,
                Metric {
                    id: ["job-0", "job-1"][index],
                    agent: "workflow",
                    model,
                    duration: Some(0),
                    tokens: tokens(100, 10, 0, 0),
                    ..Metric::default()
                },
            )
            .await;
        }
        let result = stats(&harness, 7, 0, NOW).await;
        let by_model = result["tokens"]["by_model"].as_object().unwrap();
        assert_eq!(by_model.keys().collect::<Vec<_>>(), ["gpt-6-luna"]);
        assert_eq!(
            (
                &by_model["gpt-6-luna"]["input"],
                &by_model["gpt-6-luna"]["jobs"]
            ),
            (&json!(200), &json!(2))
        );
    }

    #[tokio::test]
    async fn an_empty_backend_and_model_are_unassigned() {
        let harness = metrics_db().await;
        add_job(
            &harness,
            Metric {
                id: "unassigned",
                agent: "workflow",
                target: "",
                backend: "",
                model: "",
                tokens: tokens(100, 0, 0, 0),
                ..Metric::default()
            },
        )
        .await;
        let result = stats(&harness, 7, 0, NOW).await;
        // The fixture job without attempt rows is unassigned too.
        assert_eq!(result["tokens"]["by_backend"]["unassigned"]["jobs"], 2);
        assert_eq!(result["tokens"]["by_model"]["unassigned"]["jobs"], 2);
    }

    // ---- breakdown -------------------------------------------------------------------------------------------

    async fn breakdown_db() -> Harness {
        let harness = empty_db().await;
        for (id, profile, agent, target, state) in [
            ("b1", "balanced", "review", "t2", "failed"),
            ("b2", "balanced", "worker", "t1", "succeeded"),
            ("b3", "balanced", "worker", "t1", "succeeded"),
            ("b4", "balanced", "worker", "t1", "failed"),
            ("a1", "alpha", "review", "t1", "succeeded"),
            ("u1", "", "worker", "", "succeeded"),
        ] {
            add_job(
                &harness,
                Metric {
                    id,
                    profile,
                    agent,
                    target,
                    state,
                    backend: "claude",
                    ..Metric::default()
                },
            )
            .await;
        }
        add_job(
            &harness,
            Metric {
                id: "old",
                finished: "2025-01-01T00:00:00+00:00",
                profile: "alpha",
                agent: "review",
                target: "t1",
                backend: "claude",
                ..Metric::default()
            },
        )
        .await;
        harness
    }

    #[tokio::test]
    async fn the_breakdown_counts_rows_in_order_with_unknown_fallbacks() {
        let harness = breakdown_db().await;
        let result = stats(&harness, 7, 0, NOW).await;
        let row = |profile: &str, agent: &str, target: &str, state: &str, jobs: i64| json!({"profile": profile, "agent": agent, "target": target, "state": state, "jobs": jobs});
        assert_eq!(
            result["work_delegated"]["breakdown"],
            json!([
                row("alpha", "review", "t1", "succeeded", 1),
                row("balanced", "review", "t2", "failed", 1),
                row("balanced", "worker", "t1", "failed", 1),
                row("balanced", "worker", "t1", "succeeded", 2),
                row("unknown", "worker", "unknown", "succeeded", 1),
            ])
        );
        assert_eq!(
            result["work_delegated"]["by_agent"],
            json!({"worker": {"failed": 1, "succeeded": 3}, "review": {"failed": 1, "succeeded": 1}})
        );
        assert_eq!(
            result["work_delegated"]["by_state"],
            json!({"failed": 2, "succeeded": 4})
        );
    }

    #[tokio::test]
    async fn the_breakdown_is_empty_without_jobs_in_the_window() {
        let harness = breakdown_db().await;
        let result = stats(&harness, 1, 0, "2026-03-01T00:00:00+00:00").await;
        assert_eq!(result["work_delegated"]["breakdown"], json!([]));
    }

    // ---- the row query ---------------------------------------------------------------------------------------

    #[tokio::test]
    async fn the_row_query_uses_the_stats_index_and_handles_zero_and_many_attempts() {
        let harness = metrics_db().await;
        let terminal = terminal_states();
        let sql = format!(
            "{ROWS_PREFIX}{}{ROWS_SUFFIX}",
            vec!["?"; terminal.len()].join(",")
        );
        let start = "2026-01-01T00:00:00+00:00".to_owned();
        let (plan_sql, plan_terminal, plan_start) = (
            format!("EXPLAIN QUERY PLAN {sql}"),
            terminal.clone(),
            start.clone(),
        );
        let plan = db(&harness)
            .read(move |connection| {
                let mut parameters: Vec<&str> = plan_terminal.iter().map(String::as_str).collect();
                parameters.push(&plan_start);
                query_rows(connection, &plan_sql, params_from_iter(parameters))
            })
            .await
            .unwrap();
        let details: Vec<&str> = plan.iter().map(|row| text_of(row, "detail")).collect();
        assert!(
            details
                .iter()
                .any(|step| step.contains("jobs_state_finished_idx")),
            "{details:?}"
        );

        exec(db(&harness), "DELETE FROM attempts", params![]).await;
        exec(db(&harness), "DELETE FROM jobs", params![]).await;
        exec(
            db(&harness),
            "INSERT INTO jobs(id, project_id, agent, profile, session, state, plan_json, created_at, finished_at, updated_at) \
             VALUES ('zero-att', 'p', 'review', 'balanced', 's', 'succeeded', '{}', '2026-01-02T00:00:00+00:00', NULL, '2026-01-02T01:00:00+00:00')",
            params![],
        ).await;
        exec(
            db(&harness),
            "INSERT INTO jobs(id, project_id, agent, profile, session, state, plan_json, created_at, finished_at, updated_at) \
             VALUES ('multi-att', 'p', 'worker', 'balanced', 's', 'succeeded', '{}', '2026-01-02T00:00:00+00:00', '2026-01-02T02:00:00+00:00', '2026-01-02T02:00:00+00:00')",
            params![],
        ).await;
        // Out of seq order: the latest seq decides the target, the backend, and the model.
        for (
            seq,
            reason,
            target,
            backend,
            model,
            state,
            started,
            duration,
            input,
            output,
            read,
            write,
        ) in [
            (
                3,
                "fallback",
                "t3",
                "pi",
                None,
                "succeeded",
                "2026-01-02T02:00:00+00:00",
                300,
                30,
                3,
                2,
                1,
            ),
            (
                1,
                "initial",
                "t1",
                "claude",
                Some("m1"),
                "failed",
                "2026-01-02T01:58:00+00:00",
                100,
                10,
                1,
                0,
                0,
            ),
            (
                2,
                "retry",
                "t2",
                "codex",
                Some("m2"),
                "failed",
                "2026-01-02T01:59:00+00:00",
                200,
                20,
                2,
                1,
                0,
            ),
        ] {
            exec(
                db(&harness),
                "INSERT INTO attempts(job_id, seq, reason, target, backend, model, state, started_at, duration_ms, \
                 tok_input, tok_output, tok_cache_read, tok_cache_write) VALUES ('multi-att', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![seq, reason, target, backend, model, state, started, duration, input, output, read, write],
            ).await;
        }
        let rows = db(&harness)
            .read(move |connection| {
                let mut parameters: Vec<&str> = terminal.iter().map(String::as_str).collect();
                parameters.push(&start);
                query_rows(connection, &sql, params_from_iter(parameters))
            })
            .await
            .unwrap();
        let by_id = |id: &str| {
            rows.iter()
                .find(|row| text_of(row, "job_id") == id)
                .unwrap()
        };
        let zero = by_id("zero-att");
        assert_eq!(
            (
                int_of(zero, "attempt_count"),
                int_of(zero, "fallback_count")
            ),
            (Some(0), Some(0))
        );
        assert_eq!(
            (text_of(zero, "backend"), text_of(zero, "target")),
            ("", "")
        );
        assert!(zero["model"].is_null() && zero["duration_ms"].is_null());
        assert_eq!(text_of(zero, "finished_at"), "2026-01-02T01:00:00+00:00");
        let multi = by_id("multi-att");
        assert_eq!(
            (
                int_of(multi, "attempt_count"),
                int_of(multi, "fallback_count")
            ),
            (Some(3), Some(1))
        );
        assert_eq!(
            (text_of(multi, "target"), text_of(multi, "backend")),
            ("t3", "pi")
        );
        assert!(multi["model"].is_null());
        assert_eq!(int_of(multi, "duration_ms"), Some(600));
        let sums = [
            "tok_input",
            "tok_output",
            "tok_cache_read",
            "tok_cache_write",
        ]
        .map(|key| int_of(multi, key));
        assert_eq!(sums, [Some(60), Some(6), Some(3), Some(1)]);
    }

    #[tokio::test]
    async fn the_token_total_equals_the_sum_of_the_backends() {
        let harness = metrics_db().await;
        for (id, backend, input, output, read, write) in [
            ("claude-cache", "claude", 150, 30, 20, 30),
            ("pi-cache", "pi", 105, 15, 10, 5),
            ("agy-cache", "agy", 50, 10, 10, 5),
        ] {
            add_job(
                &harness,
                Metric {
                    id,
                    agent: "review",
                    backend,
                    model: "unpriced",
                    duration: Some(0),
                    tokens: tokens(input, output, read, write),
                    ..Metric::default()
                },
            )
            .await;
        }
        let result = stats(&harness, 7, 0, NOW).await;
        let (total, by_backend) = (
            &result["tokens"]["total"],
            result["tokens"]["by_backend"].as_object().unwrap(),
        );
        let mut keys: Vec<&String> = total.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "cache_hit_ratio",
                "cache_read",
                "cache_write",
                "input",
                "jobs",
                "output",
                "uncached_input"
            ]
        );
        for key in [
            "input",
            "uncached_input",
            "output",
            "cache_read",
            "cache_write",
            "jobs",
        ] {
            let sum: i64 = by_backend
                .values()
                .map(|entry| entry[key].as_i64().unwrap())
                .sum();
            assert_eq!(total[key].as_i64().unwrap(), sum, "{key}");
        }
        let (read, uncached) = (
            total["cache_read"].as_f64().unwrap(),
            total["uncached_input"].as_f64().unwrap(),
        );
        close(&total["cache_hit_ratio"], read / (uncached + read));
    }

    #[tokio::test]
    async fn the_token_total_is_zero_when_empty_or_without_tokens() {
        let harness = metrics_db().await;
        let empty = stats(&harness, 1, 0, "2026-03-01T00:00:00+00:00").await;
        let zero = |jobs: i64| json!({"input": 0, "uncached_input": 0, "output": 0, "cache_read": 0, "cache_write": 0, "jobs": jobs, "cache_hit_ratio": 0.0});
        assert_eq!(empty["tokens"]["total"], zero(0));

        exec(db(&harness), "DELETE FROM attempts", params![]).await;
        exec(db(&harness), "DELETE FROM jobs", params![]).await;
        add_job(
            &harness,
            Metric {
                id: "no-tokens",
                finished: "2026-01-02T00:00:00+00:00",
                agent: "review",
                backend: "claude",
                duration: Some(0),
                ..Metric::default()
            },
        )
        .await;
        let result = stats(&harness, 7, 0, NOW).await;
        assert_eq!(result["tokens"]["total"], zero(1));
    }

    // ---- the series ------------------------------------------------------------------------------------------

    fn empty_bucket(start_s: i64) -> Value {
        json!({
            "start_s": start_s, "jobs_finished_by_state": {}, "success_rate_by_target": {},
            "mean_attempt_duration_ms_by_project": {}, "tokens_by_model": {}, "attempts_by_reason": {},
            "new_sessions_by_target": {}, "new_sessions_unknown": 0,
        })
    }

    #[tokio::test]
    async fn the_series_has_the_bucket_size_the_count_and_the_empty_shape() {
        let harness = empty_db().await;
        for (days, bucket_s, edge_count, other_count) in [
            (1, 3600, 24, 25),
            (7, 21600, 28, 29),
            (30, 86400, 30, 31),
            (365, 86400, 365, 366),
        ] {
            let edge = moment("2026-01-03T00:00:00+00:00");
            let on_edge = get_stats(db(&harness), days, 0, Some(edge), None)
                .await
                .unwrap();
            assert_eq!(on_edge["bucket_s"], bucket_s);
            let series = on_edge["series"].as_array().unwrap();
            assert_eq!(series.len(), edge_count, "{days} days");
            let starts: Vec<i64> = series
                .iter()
                .map(|entry| entry["start_s"].as_i64().unwrap())
                .collect();
            assert!(starts.windows(2).all(|pair| pair[1] - pair[0] == bucket_s));
            assert_eq!(starts[0], edge.secs() - days * 86_400);
            assert_eq!(starts[edge_count - 1], edge.secs() - bucket_s);
            for (entry, start_s) in series.iter().zip(&starts) {
                assert_eq!(entry, &empty_bucket(*start_s));
            }
            for now in [
                "2026-01-03T00:17:42+00:00",
                "2026-01-03T00:00:00.000001+00:00",
            ] {
                let result = stats(&harness, days, 0, now).await;
                assert_eq!(
                    result["series"].as_array().unwrap().len(),
                    other_count,
                    "{days} days at {now}"
                );
            }
        }
    }

    #[tokio::test]
    async fn the_bucket_edges_follow_the_exact_offset() {
        let harness = empty_db().await;
        for (days, offset, now, count, first) in [
            (
                1,
                345,
                "2026-01-03T00:15:00+00:00",
                24,
                "2026-01-02T00:15:00+00:00",
            ),
            (
                7,
                345,
                "2026-01-03T00:15:00+00:00",
                28,
                "2025-12-27T00:15:00+00:00",
            ),
            (
                1,
                345,
                "2026-01-03T00:00:00+00:00",
                25,
                "2026-01-01T23:15:00+00:00",
            ),
            (
                30,
                -210,
                "2026-01-03T03:30:00+00:00",
                30,
                "2025-12-04T03:30:00+00:00",
            ),
            (
                30,
                -210,
                "2026-01-03T00:00:00+00:00",
                31,
                "2025-12-03T03:30:00+00:00",
            ),
            (
                30,
                120,
                "2026-01-02T22:00:00+00:00",
                30,
                "2025-12-03T22:00:00+00:00",
            ),
            (
                7,
                0,
                "2026-01-03T06:00:00+00:00",
                28,
                "2025-12-27T06:00:00+00:00",
            ),
        ] {
            let result = stats(&harness, days, offset, now).await;
            let series = result["series"].as_array().unwrap();
            assert_eq!(series.len(), count, "{days} {offset} {now}");
            assert_eq!(
                series[0]["start_s"],
                moment(first).secs(),
                "{days} {offset} {now}"
            );
            let bucket_s = result["bucket_s"].as_i64().unwrap();
            for entry in series {
                assert_eq!(
                    (entry["start_s"].as_i64().unwrap() + offset * 60).rem_euclid(bucket_s),
                    0
                );
            }
        }
    }

    async fn add_state_job(harness: &Harness, id: &str, state: &str, finished: &str) {
        exec(
            db(harness),
            "INSERT INTO jobs(id, project_id, agent, profile, session, state, plan_json, created_at, finished_at, updated_at) \
             VALUES (?, 'p', 'worker', 'balanced', 's', ?, '{}', ?, ?, ?)",
            params![id, state, finished, finished, finished],
        )
        .await;
    }

    #[tokio::test]
    async fn the_bucket_and_window_boundaries_hold_to_the_microsecond() {
        let harness = empty_db().await;
        // With +345 the one-hour edges fall at :15 past each UTC hour. The window is [2026-01-02T00:30Z, 2026-01-03T00:30Z).
        for (id, state, finished) in [
            (
                "before-start",
                "succeeded",
                "2026-01-02T00:29:59.999999+00:00",
            ),
            ("at-start", "succeeded", "2026-01-02T00:30:00+00:00"),
            ("before-edge", "failed", "2026-01-02T01:14:59.999999+00:00"),
            ("at-edge", "cancelled", "2026-01-02T01:15:00+00:00"),
            (
                "before-end",
                "interrupted",
                "2026-01-03T00:29:59.999999+00:00",
            ),
            ("at-end", "succeeded", "2026-01-03T00:30:00+00:00"),
            ("after-end", "succeeded", "2026-01-03T00:30:01+00:00"),
        ] {
            add_state_job(&harness, id, state, finished).await;
        }
        let result = stats(&harness, 1, 345, "2026-01-03T00:30:00+00:00").await;
        let series = result["series"].as_array().unwrap();
        assert_eq!(series.len(), 25);
        assert_eq!(
            bucket(&result, "2026-01-02T00:15:00+00:00")["jobs_finished_by_state"],
            json!({"succeeded": 1, "failed": 1})
        );
        assert_eq!(
            bucket(&result, "2026-01-02T01:15:00+00:00")["jobs_finished_by_state"],
            json!({"cancelled": 1})
        );
        assert_eq!(
            bucket(&result, "2026-01-03T00:15:00+00:00")["jobs_finished_by_state"],
            json!({"interrupted": 1})
        );
        let total: i64 = series
            .iter()
            .flat_map(|entry| {
                entry["jobs_finished_by_state"]
                    .as_object()
                    .unwrap()
                    .values()
            })
            .map(|count| count.as_i64().unwrap())
            .sum();
        assert_eq!(total, 4);
    }

    #[derive(Clone)]
    struct At<'a> {
        job: &'a str,
        seq: i64,
        reason: &'a str,
        target: &'a str,
        backend: &'a str,
        model: Option<&'a str>,
        state: &'a str,
        started: &'a str,
        finished: Option<&'a str>,
        duration: Option<i64>,
        tokens: [Option<i64>; 4],
        new_session: Option<i64>,
    }

    impl Default for At<'_> {
        fn default() -> Self {
            At {
                job: "",
                seq: 1,
                reason: "initial",
                target: "primary",
                backend: "codex",
                model: Some("gpt-5"),
                state: "succeeded",
                started: "",
                finished: None,
                duration: None,
                tokens: [None; 4],
                new_session: None,
            }
        }
    }

    async fn add_attempt(harness: &Harness, row: At<'_>) {
        exec(
            db(harness),
            "INSERT INTO attempts(job_id, seq, reason, target, backend, model, state, started_at, finished_at, duration_ms, \
             tok_input, tok_output, tok_cache_read, tok_cache_write, new_session) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                row.job, row.seq, row.reason, row.target, row.backend, row.model, row.state, row.started,
                row.finished, row.duration, row.tokens[0], row.tokens[1], row.tokens[2], row.tokens[3], row.new_session
            ],
        )
        .await;
    }

    #[tokio::test]
    async fn failover_credits_each_attempt_with_its_tokens_and_duration() {
        let harness = empty_db().await;
        add_state_job(
            &harness,
            "failover-job",
            "succeeded",
            "2026-01-02T12:20:00+00:00",
        )
        .await;
        add_attempt(
            &harness,
            At {
                job: "failover-job",
                target: "t-claude",
                backend: "claude",
                model: Some("anthropic/claude-alpha"),
                state: "failed",
                started: "2026-01-02T12:05:00+00:00",
                finished: Some("2026-01-02T12:10:00+00:00"),
                duration: Some(5000),
                tokens: tokens(150, 30, 20, 30),
                ..At::default()
            },
        )
        .await;
        add_attempt(
            &harness,
            At {
                job: "failover-job",
                seq: 2,
                reason: "fallback",
                target: "t-codex",
                backend: "codex",
                model: Some("openai-codex/gpt-beta"),
                started: "2026-01-02T12:12:00+00:00",
                finished: Some("2026-01-02T12:20:00+00:00"),
                duration: Some(15000),
                tokens: tokens(100, 10, 40, 5),
                ..At::default()
            },
        )
        .await;

        let result = stats(&harness, 1, 0, NOW).await;
        let entry = bucket(&result, "2026-01-02T12:00:00+00:00");

        assert_eq!(entry["jobs_finished_by_state"], json!({"succeeded": 1}));
        assert_eq!(entry["success_rate_by_target"], json!({"t-codex": 1.0}));
        assert!(entry.get("mean_attempt_duration_ms_by_target").is_none());
        assert_eq!(
            entry["mean_attempt_duration_ms_by_project"],
            json!({"/p": 10000.0})
        );
        assert_eq!(entry["tokens_by_model"]["claude-alpha"]["total"], 180);
        close(
            &entry["tokens_by_model"]["claude-alpha"]["cache_hit_ratio"],
            20.0 / 120.0,
        );
        assert_eq!(entry["tokens_by_model"]["gpt-beta"]["total"], 115);
        close(
            &entry["tokens_by_model"]["gpt-beta"]["cache_hit_ratio"],
            0.4,
        );
        assert_eq!(
            entry["attempts_by_reason"],
            json!({"initial": 1, "fallback": 1})
        );
    }

    const B10: &str = "2026-01-02T10:15:00+00:00";
    const B11: &str = "2026-01-02T11:15:00+00:00";

    async fn add_attempt_job(
        harness: &Harness,
        id: &str,
        state: &str,
        finished: Option<&str>,
        updated: &str,
        row: At<'_>,
    ) {
        exec(
            db(harness),
            "INSERT INTO jobs(id, project_id, agent, profile, session, state, plan_json, created_at, finished_at, updated_at) \
             VALUES (?, 'p', 'worker', 'balanced', 's', ?, '{}', ?, ?, ?)",
            params![id, state, updated, finished, updated],
        )
        .await;
        add_attempt(harness, At { job: id, ..row }).await;
    }

    #[tokio::test]
    async fn the_series_handles_rates_durations_tokens_and_reason_edge_cases() {
        let harness = empty_db().await;
        let n = |value: i64| Some(value);
        // Bucket 10: target t1 has a success, a failure, and a cancel: the rate is 0.5, and the durations 0, 100, and null give 50.
        add_attempt_job(
            &harness,
            "j-ok",
            "succeeded",
            Some(B10),
            B10,
            At {
                target: "t1",
                backend: "pi",
                model: Some("openrouter/shared-model"),
                started: B10,
                finished: Some(B10),
                duration: n(0),
                tokens: tokens(105, 15, 10, 5),
                ..At::default()
            },
        )
        .await;
        add_attempt_job(
            &harness,
            "j-fail",
            "failed",
            Some(B10),
            B10,
            At {
                reason: "retry",
                target: "t1",
                backend: "agy",
                model: Some("shared-model"),
                state: "failed",
                started: B10,
                finished: Some(B10),
                duration: n(100),
                tokens: tokens(50, 10, 10, 5),
                ..At::default()
            },
        )
        .await;
        add_attempt_job(
            &harness,
            "j-cancel",
            "cancelled",
            Some(B10),
            B10,
            At {
                reason: "fresh_session",
                target: "t1",
                model: Some("ignored-no-tokens"),
                state: "cancelled",
                started: B10,
                finished: Some(B10),
                ..At::default()
            },
        )
        .await;
        // Cancelled and interrupted jobs only: no success rate. Output-only tokens give a null cache hit ratio.
        add_attempt_job(
            &harness,
            "j-cancel-only",
            "cancelled",
            Some(B10),
            B10,
            At {
                target: "t-cancel-only",
                model: Some("zero-denom-model"),
                state: "cancelled",
                started: B10,
                finished: Some(B10),
                tokens: tokens(0, 50, 0, 0),
                ..At::default()
            },
        )
        .await;
        add_attempt_job(
            &harness,
            "j-int-only",
            "interrupted",
            Some(B10),
            B10,
            At {
                target: "t-cancel-only",
                backend: "claude",
                model: None,
                state: "interrupted",
                started: B10,
                finished: Some(B10),
                tokens: tokens(30, 10, 0, 30),
                ..At::default()
            },
        )
        .await;
        // A job with no attempts and no finished_at uses updated_at, and its target is "unknown".
        add_state_job(&harness, "j-no-att", "succeeded", B10).await;
        exec(
            db(&harness),
            "UPDATE jobs SET finished_at = NULL WHERE id = 'j-no-att'",
            params![],
        )
        .await;
        // An empty model joins "unassigned", and an empty target is "unknown".
        add_attempt_job(
            &harness,
            "j-empty-meta",
            "failed",
            Some(B10),
            B10,
            At {
                target: "",
                backend: "agy",
                model: Some(""),
                state: "failed",
                started: B10,
                finished: Some(B10),
                duration: n(0),
                tokens: tokens(0, 20, 0, 0),
                ..At::default()
            },
        )
        .await;
        // A running attempt counts in attempts_by_reason and nowhere else.
        add_attempt_job(
            &harness,
            "j-running",
            "running",
            None,
            B10,
            At {
                reason: "fallback",
                target: "t-running",
                model: Some("running-model"),
                state: "running",
                started: B10,
                ..At::default()
            },
        )
        .await;
        // An attempt that starts in bucket 10 and ends in bucket 11: the reason counts in 10, duration and tokens in 11.
        add_attempt_job(
            &harness,
            "j-cross-bucket",
            "succeeded",
            Some(B11),
            B11,
            At {
                reason: "retry",
                target: "t-cross",
                model: Some("cross-model"),
                started: B10,
                finished: Some(B11),
                duration: n(420),
                tokens: tokens(40, 5, 10, 0),
                ..At::default()
            },
        )
        .await;
        // An attempt that starts before the window and ends in bucket 11: no reason, duration and tokens in 11.
        add_attempt_job(
            &harness,
            "j-pre-window",
            "succeeded",
            Some(B11),
            B11,
            At {
                target: "t-pre",
                model: Some("pre-model"),
                started: "2026-01-01T23:55:00+00:00",
                finished: Some(B11),
                duration: n(800),
                tokens: tokens(20, 5, 0, 0),
                ..At::default()
            },
        )
        .await;
        // An attempt that starts in bucket 11 and ends at the window end: the reason counts, duration and tokens do not.
        add_attempt_job(
            &harness,
            "j-post-window",
            "succeeded",
            Some(NOW),
            NOW,
            At {
                reason: "fresh_session",
                target: "t-post",
                model: Some("post-model"),
                started: B11,
                finished: Some(NOW),
                duration: n(999),
                tokens: tokens(100, 50, 0, 0),
                ..At::default()
            },
        )
        .await;

        let result = stats(&harness, 1, 0, NOW).await;
        let (ten, eleven) = (
            bucket(&result, "2026-01-02T10:00:00+00:00"),
            bucket(&result, "2026-01-02T11:00:00+00:00"),
        );

        assert_eq!(
            ten["jobs_finished_by_state"],
            json!({"succeeded": 2, "failed": 2, "cancelled": 2, "interrupted": 1})
        );
        assert_eq!(
            ten["success_rate_by_target"],
            json!({"t1": 0.5, "unknown": 0.5})
        );
        assert!(ten.get("mean_attempt_duration_ms_by_target").is_none());
        close(
            &ten["mean_attempt_duration_ms_by_project"]["/p"],
            100.0 / 3.0,
        );
        // shared-model joins pi (uncached 90, read 10, write 5, output 15: 120) and agy (50, 10, 5, 10: 75).
        assert_eq!(ten["tokens_by_model"]["shared-model"]["total"], 195);
        close(
            &ten["tokens_by_model"]["shared-model"]["cache_hit_ratio"],
            0.125,
        );
        assert_eq!(
            ten["tokens_by_model"]["zero-denom-model"],
            json!({"total": 50, "cache_hit_ratio": null})
        );
        assert_eq!(
            ten["tokens_by_model"]["unassigned"],
            json!({"total": 60, "cache_hit_ratio": null})
        );
        assert!(ten["tokens_by_model"].get("ignored-no-tokens").is_none());
        assert!(ten["tokens_by_model"].get("running-model").is_none());
        assert_eq!(
            ten["attempts_by_reason"],
            json!({"initial": 4, "retry": 2, "fresh_session": 1, "fallback": 1})
        );

        assert_eq!(eleven["jobs_finished_by_state"], json!({"succeeded": 2}));
        assert_eq!(
            eleven["success_rate_by_target"],
            json!({"t-cross": 1.0, "t-pre": 1.0})
        );
        assert_eq!(
            eleven["mean_attempt_duration_ms_by_project"],
            json!({"/p": 610.0})
        );
        assert_eq!(eleven["tokens_by_model"]["cross-model"]["total"], 45);
        close(
            &eleven["tokens_by_model"]["cross-model"]["cache_hit_ratio"],
            0.25,
        );
        assert_eq!(
            eleven["tokens_by_model"]["pre-model"],
            json!({"total": 25, "cache_hit_ratio": 0.0})
        );
        assert_eq!(eleven["attempts_by_reason"], json!({"fresh_session": 1}));
    }

    /// A fake git that lists the repository and its one existing worktree.
    fn fake_git(repo: String, worktree: String) -> impl Fn(&str) -> Option<Vec<WorktreeEntry>> {
        move |_| {
            Some(vec![
                WorktreeEntry {
                    path: repo.clone(),
                    branch: "main".to_owned(),
                    prunable: false,
                },
                WorktreeEntry {
                    path: worktree.clone(),
                    branch: "feat".to_owned(),
                    prunable: false,
                },
            ])
        }
    }

    #[tokio::test]
    async fn the_mean_duration_by_project_merges_worktrees_and_removed_roots_and_keeps_unmapped_roots()
     {
        let directory = tempfile::tempdir().unwrap();
        let repo = directory.path().join("app");
        let worktree = repo.join(".claude").join("worktrees").join("feat");
        std::fs::create_dir_all(&worktree).unwrap();
        let (repo_text, worktree_text) = (
            repo.to_string_lossy().into_owned(),
            worktree.to_string_lossy().into_owned(),
        );
        let gone = repo
            .join(".claude")
            .join("worktrees")
            .join("gone")
            .to_string_lossy()
            .into_owned();
        let orphan = directory
            .path()
            .join("missing")
            .join("orphan")
            .to_string_lossy()
            .into_owned();
        let harness = empty_db().await;
        for (id, root) in [
            ("p-main", &repo_text),
            ("p-wt1", &worktree_text),
            ("p-removed-wt", &gone),
            ("p-removed-orphan", &orphan),
            ("p-miss", &"/unmapped/repo".to_owned()),
        ] {
            exec(
                db(&harness),
                "INSERT INTO projects(id, root, created_at) VALUES (?, ?, 'now')",
                params![id, root.clone()],
            )
            .await;
        }
        for (job, project, duration, finished) in [
            ("j-main-1", "p-main", Some(100), B10),
            ("j-main-null", "p-main", None, B10),
            ("j-wt-1", "p-wt1", Some(500), B10),
            ("j-wt-2", "p-wt1", Some(500), B10),
            ("j-wt-zero", "p-wt1", Some(0), B10),
            ("j-rem-wt", "p-removed-wt", Some(200), B10),
            ("j-rem-orphan", "p-removed-orphan", Some(400), B10),
            ("j-miss", "p-miss", Some(0), B10),
            ("j-b11-null", "p-main", None, B11),
        ] {
            exec(
                db(&harness),
                "INSERT INTO jobs(id, project_id, agent, profile, session, state, plan_json, created_at, finished_at, updated_at) \
                 VALUES (?, ?, 'worker', 'base', 's', 'succeeded', '{}', ?, ?, ?)",
                params![job, project, finished, finished, finished],
            ).await;
            add_attempt(
                &harness,
                At {
                    job,
                    started: finished,
                    finished: Some(finished),
                    duration,
                    ..At::default()
                },
            )
            .await;
        }
        let map = RepoMap::default();
        let git = fake_git(repo_text.clone(), worktree_text.clone());
        map.refresh_with(
            &[
                repo_text.clone(),
                worktree_text.clone(),
                gone.clone(),
                orphan.clone(),
            ],
            &git,
        );

        let mapped = get_stats(db(&harness), 1, 0, Some(moment(NOW)), Some(&map))
            .await
            .unwrap();
        let ten = bucket(&mapped, "2026-01-02T10:00:00+00:00");
        let group = crate::api::http::repos::normalize_path(&repo_text);
        close(
            &ten["mean_attempt_duration_ms_by_project"][group.as_str()],
            275.0,
        );
        close(
            &ten["mean_attempt_duration_ms_by_project"][REMOVED_WORKTREES_GROUP],
            300.0,
        );
        assert_eq!(
            ten["mean_attempt_duration_ms_by_project"]["/unmapped/repo"],
            0.0
        );
        assert_eq!(
            ten["mean_attempt_duration_ms_by_project"]
                .as_object()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            bucket(&mapped, "2026-01-02T11:00:00+00:00")["mean_attempt_duration_ms_by_project"],
            json!({})
        );
        assert_eq!(
            bucket(&mapped, "2026-01-02T09:00:00+00:00")["mean_attempt_duration_ms_by_project"],
            json!({})
        );

        let raw = stats(&harness, 1, 0, NOW).await;
        let durations =
            &bucket(&raw, "2026-01-02T10:00:00+00:00")["mean_attempt_duration_ms_by_project"];
        assert_eq!(durations[repo_text.as_str()], 100.0);
        close(&durations[worktree_text.as_str()], 1000.0 / 3.0);
        assert_eq!(durations[gone.as_str()], 200.0);
        assert_eq!(durations[orphan.as_str()], 400.0);
        assert_eq!(durations["/unmapped/repo"], 0.0);
    }

    // ---- new sessions ----------------------------------------------------------------------------------------

    async fn session_job(harness: &Harness, id: &str, project: &str, agent: &str, state: &str) {
        exec(
            db(harness),
            "INSERT OR IGNORE INTO projects(id, root, created_at) VALUES (?, ?, 'now')",
            params![project, format!("/{project}")],
        )
        .await;
        let finished: Option<&str> = if state == "running" { None } else { Some(B10) };
        exec(
            db(harness),
            "INSERT INTO jobs(id, project_id, agent, profile, session, state, plan_json, created_at, finished_at, updated_at) \
             VALUES (?, ?, ?, 'base', 's', ?, '{}', ?, ?, ?)",
            params![id, project, agent, state, B10, finished, B10],
        ).await;
    }

    #[tokio::test]
    async fn new_sessions_count_by_target_agent_project_and_bucket() {
        let harness = empty_db().await;
        session_job(&harness, "j1", "pa", "worker", "succeeded").await;
        session_job(&harness, "j2", "pb", "review", "succeeded").await;
        for (job, seq, target, backend, started, new_session) in [
            ("j1", 1, "t-b", "codex", B10, 1),
            ("j1", 2, "t-b", "codex", B10, 0),
            ("j1", 3, "t-a", "claude", B11, 1),
            ("j2", 1, "t-a", "claude", B10, 1),
            ("j2", 2, "t-b", "codex", B10, 1),
        ] {
            add_attempt(
                &harness,
                At {
                    job,
                    seq,
                    target,
                    backend,
                    started,
                    new_session: Some(new_session),
                    ..At::default()
                },
            )
            .await;
        }
        let result = stats(&harness, 1, 0, NOW).await;
        assert_eq!(
            result["new_sessions"],
            json!({
                "total": 4, "unknown_attempts": 0,
                "by_target": [
                    {"target": "t-a", "backend": "claude", "sessions": 2},
                    {"target": "t-b", "backend": "codex", "sessions": 2},
                ],
                "by_agent": {"worker": 2, "review": 2},
                "by_project": {"/pa": 2, "/pb": 2},
            })
        );
        let ten = bucket(&result, "2026-01-02T10:00:00+00:00");
        assert_eq!(ten["new_sessions_by_target"], json!({"t-b": 2, "t-a": 1}));
        assert_eq!(ten["new_sessions_unknown"], 0);
        assert_eq!(
            bucket(&result, "2026-01-02T11:00:00+00:00")["new_sessions_by_target"],
            json!({"t-a": 1})
        );
        assert_eq!(
            bucket(&result, "2026-01-02T09:00:00+00:00")["new_sessions_by_target"],
            json!({})
        );
    }

    #[tokio::test]
    async fn attempts_without_the_new_session_flag_count_as_unknown_not_zero() {
        let harness = empty_db().await;
        session_job(&harness, "j1", "pa", "worker", "succeeded").await;
        add_attempt(
            &harness,
            At {
                job: "j1",
                started: B10,
                ..At::default()
            },
        )
        .await;
        add_attempt(
            &harness,
            At {
                job: "j1",
                seq: 2,
                started: B11,
                ..At::default()
            },
        )
        .await;
        let result = stats(&harness, 1, 0, NOW).await;
        assert_eq!(
            result["new_sessions"],
            json!({"total": 0, "unknown_attempts": 2, "by_target": [], "by_agent": {}, "by_project": {}})
        );
        assert_eq!(
            bucket(&result, "2026-01-02T10:00:00+00:00")["new_sessions_unknown"],
            1
        );
        assert_eq!(
            bucket(&result, "2026-01-02T11:00:00+00:00")["new_sessions_unknown"],
            1
        );
        assert_eq!(
            bucket(&result, "2026-01-02T10:00:00+00:00")["new_sessions_by_target"],
            json!({})
        );
    }

    #[tokio::test]
    async fn new_sessions_in_a_mixed_window_include_a_running_attempt() {
        let harness = empty_db().await;
        session_job(&harness, "j1", "pa", "worker", "succeeded").await;
        session_job(&harness, "j2", "pa", "worker", "running").await;
        add_attempt(
            &harness,
            At {
                job: "j1",
                target: "t-a",
                started: B10,
                ..At::default()
            },
        )
        .await;
        add_attempt(
            &harness,
            At {
                job: "j1",
                seq: 2,
                target: "t-a",
                started: B10,
                new_session: Some(0),
                ..At::default()
            },
        )
        .await;
        add_attempt(
            &harness,
            At {
                job: "j1",
                seq: 3,
                target: "t-a",
                started: B10,
                new_session: Some(1),
                ..At::default()
            },
        )
        .await;
        add_attempt(
            &harness,
            At {
                job: "j2",
                target: "",
                backend: "",
                state: "running",
                started: B10,
                new_session: Some(1),
                ..At::default()
            },
        )
        .await;
        let result = stats(&harness, 1, 0, NOW).await;
        let sessions = &result["new_sessions"];
        assert_eq!(
            (&sessions["total"], &sessions["unknown_attempts"]),
            (&json!(2), &json!(1))
        );
        assert_eq!(
            sessions["by_target"],
            json!([{"target": "", "backend": "", "sessions": 1}, {"target": "t-a", "backend": "codex", "sessions": 1}])
        );
        assert_eq!(sessions["by_agent"], json!({"worker": 2}));
        assert_eq!(sessions["by_project"], json!({"/pa": 2}));
        let ten = bucket(&result, "2026-01-02T10:00:00+00:00");
        assert_eq!(ten["new_sessions_by_target"], json!({"t-a": 1, "": 1}));
        assert_eq!(ten["new_sessions_unknown"], 1);
    }

    #[tokio::test]
    async fn host_jobs_count_as_jobs_and_skip_token_failover_and_new_session_metrics() {
        let harness = empty_db().await;
        session_job(&harness, "daemon", "pa", "worker", "succeeded").await;
        session_job(&harness, "host", "pa", "worker", "succeeded").await;
        exec(
            db(&harness),
            "UPDATE jobs SET owner='host' WHERE id='host'",
            params![],
        )
        .await;
        add_attempt(
            &harness,
            At {
                job: "daemon",
                target: "t-a",
                backend: "claude",
                model: Some("m1"),
                started: B10,
                finished: Some(B10),
                duration: Some(1000),
                tokens: [Some(10), Some(5), None, None],
                new_session: Some(1),
                ..At::default()
            },
        )
        .await;
        add_attempt(
            &harness,
            At {
                job: "host",
                target: "host",
                backend: "claude",
                model: Some("sonnet"),
                started: B10,
                finished: Some(B10),
                duration: Some(2000),
                tokens: [Some(100), Some(50), None, None],
                new_session: Some(1),
                ..At::default()
            },
        )
        .await;
        let result = stats(&harness, 1, 0, NOW).await;
        assert_eq!(
            result["work_delegated"]["by_state"],
            json!({"succeeded": 2})
        );
        assert_eq!(
            result["work_delegated"]["by_agent"],
            json!({"worker": {"succeeded": 2}})
        );
        let total = &result["tokens"]["total"];
        assert_eq!(
            (&total["jobs"], &total["input"], &total["output"]),
            (&json!(1), &json!(10), &json!(5))
        );
        assert_eq!(
            result["tokens"]["by_target"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["t-a"]
        );
        assert_eq!(
            result["failover_saves"]["attempts_by_reason"],
            json!({"initial": 1})
        );
        assert_eq!(result["new_sessions"]["total"], 1);
        assert_eq!(
            result["new_sessions"]["by_target"],
            json!([{"target": "t-a", "backend": "claude", "sessions": 1}])
        );
        let ten = bucket(&result, "2026-01-02T10:00:00+00:00");
        assert_eq!(ten["jobs_finished_by_state"], json!({"succeeded": 2}));
        assert_eq!(ten["attempts_by_reason"], json!({"initial": 1}));
        assert_eq!(ten["new_sessions_by_target"], json!({"t-a": 1}));
        assert_eq!(
            ten["tokens_by_model"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["m1"]
        );
    }

    // ---- values that Python computed once ----------------------------------------------------------------------

    /// The jobs of the Python run that made GOLDEN: one terminal job with one attempt each.
    const GOLDEN_ROWS: &str = r#"[{"id":"g1","agent":"worker","target":"t1","backend":"claude","model":"anthropic/m1","state":"succeeded","started":"2026-01-09T23:25:00+00:00","finished":"2026-01-09T23:30:00+00:00","dur":300000,"tok":[100,10,20,5],"reason":"initial","ns":1},{"id":"g2","agent":"worker","target":"t2","backend":"codex","model":"m2","state":"failed","started":"2026-01-08T00:05:00+00:00","finished":"2026-01-08T00:10:00+00:00","dur":600000,"tok":[80,8,30,0],"reason":"retry","ns":0},{"id":"g3","agent":"review","target":"t1","backend":"pi","model":"m1","state":"succeeded","started":"2026-01-10T05:50:00+00:00","finished":"2026-01-10T05:59:59+00:00","dur":599000,"tok":[50,5,10,5],"reason":"fallback","ns":1},{"id":"g4","agent":"worker","target":"t1","backend":"claude","model":"m1","state":"succeeded","started":"2026-01-04T18:00:00+00:00","finished":"2026-01-04T18:30:00+00:00","dur":1800000,"tok":[10,1,0,0],"reason":"initial","ns":null},{"id":"g5","agent":"review","target":"t2","backend":"codex","model":"m2","state":"cancelled","started":"2026-01-10T10:30:00+00:00","finished":"2026-01-10T11:00:00+00:00","dur":null,"tok":[null,null,null,null],"reason":"fresh_session","ns":1},{"id":"g6","agent":"worker","target":"t2","backend":"codex","model":"m2","state":"succeeded","started":"2026-01-02T12:00:00+00:00","finished":"2026-01-02T12:01:00+00:00","dur":60000,"tok":[5,5,0,0],"reason":"initial","ns":0},{"id":"g7","agent":"worker","target":"t1","backend":"claude","model":"m1","state":"succeeded","started":"2026-01-10T11:40:00+00:00","finished":"2026-01-10T11:59:59.999999+00:00","dur":1199999,"tok":[7,3,1,1],"reason":"initial","ns":1}]"#;

    /// `get_stats` of Python on GOLDEN_ROWS at 2026-01-10T12:00:00+00:00: for each "days:offset", every key but the series,
    /// then the series length, its first and last start, and the buckets that are not empty with their index.
    const GOLDEN: &str = r#"{"1:120":{"bucket_s":3600,"days":1,"failover_saves":{"attempts_by_reason":{"fallback":1,"fresh_session":1,"initial":2},"retries":0,"skipped_targets":1,"unknown_attempts":0,"unknown_skipped_targets":0},"first_start_s":1767960000,"last_start_s":1768042800,"new_sessions":{"by_agent":{"review":2,"worker":2},"by_project":{"/p":4},"by_target":[{"backend":"claude","sessions":2,"target":"t1"},{"backend":"pi","sessions":1,"target":"t1"},{"backend":"codex","sessions":1,"target":"t2"}],"total":4,"unknown_attempts":0},"nonempty":[[11,{"attempts_by_reason":{"initial":1},"jobs_finished_by_state":{"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":300000.0},"new_sessions_by_target":{"t1":1},"new_sessions_unknown":0,"start_s":1767999600,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.21052631578947367,"total":110}}}],[17,{"attempts_by_reason":{"fallback":1},"jobs_finished_by_state":{"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":599000.0},"new_sessions_by_target":{"t1":1},"new_sessions_unknown":0,"start_s":1768021200,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.2222222222222222,"total":55}}}],[22,{"attempts_by_reason":{"fresh_session":1},"jobs_finished_by_state":{},"mean_attempt_duration_ms_by_project":{},"new_sessions_by_target":{"t2":1},"new_sessions_unknown":0,"start_s":1768039200,"success_rate_by_target":{},"tokens_by_model":{}}],[23,{"attempts_by_reason":{"initial":1},"jobs_finished_by_state":{"cancelled":1,"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":1199999.0},"new_sessions_by_target":{"t1":1},"new_sessions_unknown":0,"start_s":1768042800,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.16666666666666666,"total":10}}}]],"series_len":24,"tokens":{"by_backend":{"claude":{"cache_hit_ratio":0.2079207920792079,"cache_read":21,"cache_write":6,"input":107,"jobs":2,"output":13,"uncached_input":80},"codex":{"cache_hit_ratio":0.0,"cache_read":0,"cache_write":0,"input":0,"jobs":1,"output":0,"uncached_input":0},"pi":{"cache_hit_ratio":0.2222222222222222,"cache_read":10,"cache_write":5,"input":50,"jobs":1,"output":5,"uncached_input":35}},"by_model":{"m1":{"cache_hit_ratio":0.21232876712328766,"cache_read":31,"cache_write":11,"input":157,"jobs":3,"output":18,"uncached_input":115},"m2":{"cache_hit_ratio":0.0,"cache_read":0,"cache_write":0,"input":0,"jobs":1,"output":0,"uncached_input":0}},"by_target":{"t1":{"cache_hit_ratio":0.21232876712328766,"cache_read":31,"cache_write":11,"input":157,"jobs":3,"output":18,"uncached_input":115},"t2":{"cache_hit_ratio":0.0,"cache_read":0,"cache_write":0,"input":0,"jobs":1,"output":0,"uncached_input":0}},"total":{"cache_hit_ratio":0.21232876712328766,"cache_read":31,"cache_write":11,"input":157,"jobs":4,"output":18,"uncached_input":115}},"work_delegated":{"breakdown":[{"agent":"review","jobs":1,"profile":"balanced","state":"succeeded","target":"t1"},{"agent":"review","jobs":1,"profile":"balanced","state":"cancelled","target":"t2"},{"agent":"worker","jobs":2,"profile":"balanced","state":"succeeded","target":"t1"}],"by_agent":{"review":{"cancelled":1,"succeeded":1},"worker":{"succeeded":2}},"by_state":{"cancelled":1,"succeeded":3},"daily":{"2026-01-10":{"failed":0,"succeeded":3}},"success_rate":1.0,"worker_hours":0.5830552777777778}},"30:330":{"bucket_s":86400,"days":30,"failover_saves":{"attempts_by_reason":{"fallback":1,"fresh_session":1,"initial":4,"retry":1},"retries":0,"skipped_targets":1,"unknown_attempts":0,"unknown_skipped_targets":0},"first_start_s":1765391400,"last_start_s":1767983400,"new_sessions":{"by_agent":{"review":2,"worker":2},"by_project":{"/p":4},"by_target":[{"backend":"claude","sessions":2,"target":"t1"},{"backend":"pi","sessions":1,"target":"t1"},{"backend":"codex","sessions":1,"target":"t2"}],"total":4,"unknown_attempts":1},"nonempty":[[22,{"attempts_by_reason":{"initial":1},"jobs_finished_by_state":{"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":60000.0},"new_sessions_by_target":{},"new_sessions_unknown":0,"start_s":1767292200,"success_rate_by_target":{"t2":1.0},"tokens_by_model":{"m2":{"cache_hit_ratio":0.0,"total":10}}}],[24,{"attempts_by_reason":{"initial":1},"jobs_finished_by_state":{},"mean_attempt_duration_ms_by_project":{},"new_sessions_by_target":{},"new_sessions_unknown":1,"start_s":1767465000,"success_rate_by_target":{},"tokens_by_model":{}}],[25,{"attempts_by_reason":{},"jobs_finished_by_state":{"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":1800000.0},"new_sessions_by_target":{},"new_sessions_unknown":0,"start_s":1767551400,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.0,"total":11}}}],[28,{"attempts_by_reason":{"retry":1},"jobs_finished_by_state":{"failed":1},"mean_attempt_duration_ms_by_project":{"/p":600000.0},"new_sessions_by_target":{},"new_sessions_unknown":0,"start_s":1767810600,"success_rate_by_target":{"t2":0.0},"tokens_by_model":{"m2":{"cache_hit_ratio":0.375,"total":88}}}],[30,{"attempts_by_reason":{"fallback":1,"fresh_session":1,"initial":2},"jobs_finished_by_state":{"cancelled":1,"succeeded":3},"mean_attempt_duration_ms_by_project":{"/p":699666.3333333334},"new_sessions_by_target":{"t1":3,"t2":1},"new_sessions_unknown":0,"start_s":1767983400,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.21232876712328766,"total":175}}}]],"series_len":31,"tokens":{"by_backend":{"claude":{"cache_hit_ratio":0.1891891891891892,"cache_read":21,"cache_write":6,"input":117,"jobs":3,"output":14,"uncached_input":90},"codex":{"cache_hit_ratio":0.35294117647058826,"cache_read":30,"cache_write":0,"input":85,"jobs":3,"output":13,"uncached_input":55},"pi":{"cache_hit_ratio":0.2222222222222222,"cache_read":10,"cache_write":5,"input":50,"jobs":1,"output":5,"uncached_input":35}},"by_model":{"m1":{"cache_hit_ratio":0.1987179487179487,"cache_read":31,"cache_write":11,"input":167,"jobs":4,"output":19,"uncached_input":125},"m2":{"cache_hit_ratio":0.35294117647058826,"cache_read":30,"cache_write":0,"input":85,"jobs":3,"output":13,"uncached_input":55}},"by_target":{"t1":{"cache_hit_ratio":0.1987179487179487,"cache_read":31,"cache_write":11,"input":167,"jobs":4,"output":19,"uncached_input":125},"t2":{"cache_hit_ratio":0.35294117647058826,"cache_read":30,"cache_write":0,"input":85,"jobs":3,"output":13,"uncached_input":55}},"total":{"cache_hit_ratio":0.25311203319502074,"cache_read":61,"cache_write":11,"input":252,"jobs":7,"output":32,"uncached_input":180}},"work_delegated":{"breakdown":[{"agent":"review","jobs":1,"profile":"balanced","state":"succeeded","target":"t1"},{"agent":"review","jobs":1,"profile":"balanced","state":"cancelled","target":"t2"},{"agent":"worker","jobs":3,"profile":"balanced","state":"succeeded","target":"t1"},{"agent":"worker","jobs":1,"profile":"balanced","state":"failed","target":"t2"},{"agent":"worker","jobs":1,"profile":"balanced","state":"succeeded","target":"t2"}],"by_agent":{"review":{"cancelled":1,"succeeded":1},"worker":{"failed":1,"succeeded":4}},"by_state":{"cancelled":1,"failed":1,"succeeded":5},"daily":{"2026-01-02":{"failed":0,"succeeded":1},"2026-01-05":{"failed":0,"succeeded":1},"2026-01-08":{"failed":1,"succeeded":0},"2026-01-10":{"failed":0,"succeeded":3}},"success_rate":0.8333333333333334,"worker_hours":1.2663886111111111}},"7:-60":{"bucket_s":21600,"days":7,"failover_saves":{"attempts_by_reason":{"fallback":1,"fresh_session":1,"initial":3,"retry":1},"retries":0,"skipped_targets":1,"unknown_attempts":0,"unknown_skipped_targets":0},"first_start_s":1767423600,"last_start_s":1768028400,"new_sessions":{"by_agent":{"review":2,"worker":2},"by_project":{"/p":4},"by_target":[{"backend":"claude","sessions":2,"target":"t1"},{"backend":"pi","sessions":1,"target":"t1"},{"backend":"codex","sessions":1,"target":"t2"}],"total":4,"unknown_attempts":1},"nonempty":[[5,{"attempts_by_reason":{"initial":1},"jobs_finished_by_state":{"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":1800000.0},"new_sessions_by_target":{},"new_sessions_unknown":1,"start_s":1767531600,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.0,"total":11}}}],[18,{"attempts_by_reason":{"retry":1},"jobs_finished_by_state":{"failed":1},"mean_attempt_duration_ms_by_project":{"/p":600000.0},"new_sessions_by_target":{},"new_sessions_unknown":0,"start_s":1767812400,"success_rate_by_target":{"t2":0.0},"tokens_by_model":{"m2":{"cache_hit_ratio":0.375,"total":88}}}],[26,{"attempts_by_reason":{"initial":1},"jobs_finished_by_state":{"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":300000.0},"new_sessions_by_target":{"t1":1},"new_sessions_unknown":0,"start_s":1767985200,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.21052631578947367,"total":110}}}],[27,{"attempts_by_reason":{"fallback":1},"jobs_finished_by_state":{"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":599000.0},"new_sessions_by_target":{"t1":1},"new_sessions_unknown":0,"start_s":1768006800,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.2222222222222222,"total":55}}}],[28,{"attempts_by_reason":{"fresh_session":1,"initial":1},"jobs_finished_by_state":{"cancelled":1,"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":1199999.0},"new_sessions_by_target":{"t1":1,"t2":1},"new_sessions_unknown":0,"start_s":1768028400,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.16666666666666666,"total":10}}}]],"series_len":29,"tokens":{"by_backend":{"claude":{"cache_hit_ratio":0.1891891891891892,"cache_read":21,"cache_write":6,"input":117,"jobs":3,"output":14,"uncached_input":90},"codex":{"cache_hit_ratio":0.375,"cache_read":30,"cache_write":0,"input":80,"jobs":2,"output":8,"uncached_input":50},"pi":{"cache_hit_ratio":0.2222222222222222,"cache_read":10,"cache_write":5,"input":50,"jobs":1,"output":5,"uncached_input":35}},"by_model":{"m1":{"cache_hit_ratio":0.1987179487179487,"cache_read":31,"cache_write":11,"input":167,"jobs":4,"output":19,"uncached_input":125},"m2":{"cache_hit_ratio":0.375,"cache_read":30,"cache_write":0,"input":80,"jobs":2,"output":8,"uncached_input":50}},"by_target":{"t1":{"cache_hit_ratio":0.1987179487179487,"cache_read":31,"cache_write":11,"input":167,"jobs":4,"output":19,"uncached_input":125},"t2":{"cache_hit_ratio":0.375,"cache_read":30,"cache_write":0,"input":80,"jobs":2,"output":8,"uncached_input":50}},"total":{"cache_hit_ratio":0.2584745762711864,"cache_read":61,"cache_write":11,"input":247,"jobs":6,"output":27,"uncached_input":175}},"work_delegated":{"breakdown":[{"agent":"review","jobs":1,"profile":"balanced","state":"succeeded","target":"t1"},{"agent":"review","jobs":1,"profile":"balanced","state":"cancelled","target":"t2"},{"agent":"worker","jobs":3,"profile":"balanced","state":"succeeded","target":"t1"},{"agent":"worker","jobs":1,"profile":"balanced","state":"failed","target":"t2"}],"by_agent":{"review":{"cancelled":1,"succeeded":1},"worker":{"failed":1,"succeeded":3}},"by_state":{"cancelled":1,"failed":1,"succeeded":4},"daily":{"2026-01-04":{"failed":0,"succeeded":1},"2026-01-07":{"failed":1,"succeeded":0},"2026-01-09":{"failed":0,"succeeded":1},"2026-01-10":{"failed":0,"succeeded":2}},"success_rate":0.8,"worker_hours":1.2497219444444445}},"7:120":{"bucket_s":21600,"days":7,"failover_saves":{"attempts_by_reason":{"fallback":1,"fresh_session":1,"initial":3,"retry":1},"retries":0,"skipped_targets":1,"unknown_attempts":0,"unknown_skipped_targets":0},"first_start_s":1767434400,"last_start_s":1768039200,"new_sessions":{"by_agent":{"review":2,"worker":2},"by_project":{"/p":4},"by_target":[{"backend":"claude","sessions":2,"target":"t1"},{"backend":"pi","sessions":1,"target":"t1"},{"backend":"codex","sessions":1,"target":"t2"}],"total":4,"unknown_attempts":1},"nonempty":[[5,{"attempts_by_reason":{"initial":1},"jobs_finished_by_state":{"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":1800000.0},"new_sessions_by_target":{},"new_sessions_unknown":1,"start_s":1767542400,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.0,"total":11}}}],[18,{"attempts_by_reason":{"retry":1},"jobs_finished_by_state":{"failed":1},"mean_attempt_duration_ms_by_project":{"/p":600000.0},"new_sessions_by_target":{},"new_sessions_unknown":0,"start_s":1767823200,"success_rate_by_target":{"t2":0.0},"tokens_by_model":{"m2":{"cache_hit_ratio":0.375,"total":88}}}],[26,{"attempts_by_reason":{"initial":1},"jobs_finished_by_state":{"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":300000.0},"new_sessions_by_target":{"t1":1},"new_sessions_unknown":0,"start_s":1767996000,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.21052631578947367,"total":110}}}],[27,{"attempts_by_reason":{"fallback":1},"jobs_finished_by_state":{"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":599000.0},"new_sessions_by_target":{"t1":1},"new_sessions_unknown":0,"start_s":1768017600,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.2222222222222222,"total":55}}}],[28,{"attempts_by_reason":{"fresh_session":1,"initial":1},"jobs_finished_by_state":{"cancelled":1,"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":1199999.0},"new_sessions_by_target":{"t1":1,"t2":1},"new_sessions_unknown":0,"start_s":1768039200,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.16666666666666666,"total":10}}}]],"series_len":29,"tokens":{"by_backend":{"claude":{"cache_hit_ratio":0.1891891891891892,"cache_read":21,"cache_write":6,"input":117,"jobs":3,"output":14,"uncached_input":90},"codex":{"cache_hit_ratio":0.375,"cache_read":30,"cache_write":0,"input":80,"jobs":2,"output":8,"uncached_input":50},"pi":{"cache_hit_ratio":0.2222222222222222,"cache_read":10,"cache_write":5,"input":50,"jobs":1,"output":5,"uncached_input":35}},"by_model":{"m1":{"cache_hit_ratio":0.1987179487179487,"cache_read":31,"cache_write":11,"input":167,"jobs":4,"output":19,"uncached_input":125},"m2":{"cache_hit_ratio":0.375,"cache_read":30,"cache_write":0,"input":80,"jobs":2,"output":8,"uncached_input":50}},"by_target":{"t1":{"cache_hit_ratio":0.1987179487179487,"cache_read":31,"cache_write":11,"input":167,"jobs":4,"output":19,"uncached_input":125},"t2":{"cache_hit_ratio":0.375,"cache_read":30,"cache_write":0,"input":80,"jobs":2,"output":8,"uncached_input":50}},"total":{"cache_hit_ratio":0.2584745762711864,"cache_read":61,"cache_write":11,"input":247,"jobs":6,"output":27,"uncached_input":175}},"work_delegated":{"breakdown":[{"agent":"review","jobs":1,"profile":"balanced","state":"succeeded","target":"t1"},{"agent":"review","jobs":1,"profile":"balanced","state":"cancelled","target":"t2"},{"agent":"worker","jobs":3,"profile":"balanced","state":"succeeded","target":"t1"},{"agent":"worker","jobs":1,"profile":"balanced","state":"failed","target":"t2"}],"by_agent":{"review":{"cancelled":1,"succeeded":1},"worker":{"failed":1,"succeeded":3}},"by_state":{"cancelled":1,"failed":1,"succeeded":4},"daily":{"2026-01-04":{"failed":0,"succeeded":1},"2026-01-08":{"failed":1,"succeeded":0},"2026-01-10":{"failed":0,"succeeded":3}},"success_rate":0.8,"worker_hours":1.2497219444444445}},"7:330":{"bucket_s":21600,"days":7,"failover_saves":{"attempts_by_reason":{"fallback":1,"fresh_session":1,"initial":3,"retry":1},"retries":0,"skipped_targets":1,"unknown_attempts":0,"unknown_skipped_targets":0},"first_start_s":1767421800,"last_start_s":1768026600,"new_sessions":{"by_agent":{"review":2,"worker":2},"by_project":{"/p":4},"by_target":[{"backend":"claude","sessions":2,"target":"t1"},{"backend":"pi","sessions":1,"target":"t1"},{"backend":"codex","sessions":1,"target":"t2"}],"total":4,"unknown_attempts":1},"nonempty":[[5,{"attempts_by_reason":{"initial":1},"jobs_finished_by_state":{},"mean_attempt_duration_ms_by_project":{},"new_sessions_by_target":{},"new_sessions_unknown":1,"start_s":1767529800,"success_rate_by_target":{},"tokens_by_model":{}}],[6,{"attempts_by_reason":{},"jobs_finished_by_state":{"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":1800000.0},"new_sessions_by_target":{},"new_sessions_unknown":0,"start_s":1767551400,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.0,"total":11}}}],[18,{"attempts_by_reason":{"retry":1},"jobs_finished_by_state":{"failed":1},"mean_attempt_duration_ms_by_project":{"/p":600000.0},"new_sessions_by_target":{},"new_sessions_unknown":0,"start_s":1767810600,"success_rate_by_target":{"t2":0.0},"tokens_by_model":{"m2":{"cache_hit_ratio":0.375,"total":88}}}],[26,{"attempts_by_reason":{"initial":1},"jobs_finished_by_state":{"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":300000.0},"new_sessions_by_target":{"t1":1},"new_sessions_unknown":0,"start_s":1767983400,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.21052631578947367,"total":110}}}],[27,{"attempts_by_reason":{"fallback":1},"jobs_finished_by_state":{"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":599000.0},"new_sessions_by_target":{"t1":1},"new_sessions_unknown":0,"start_s":1768005000,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.2222222222222222,"total":55}}}],[28,{"attempts_by_reason":{"fresh_session":1,"initial":1},"jobs_finished_by_state":{"cancelled":1,"succeeded":1},"mean_attempt_duration_ms_by_project":{"/p":1199999.0},"new_sessions_by_target":{"t1":1,"t2":1},"new_sessions_unknown":0,"start_s":1768026600,"success_rate_by_target":{"t1":1.0},"tokens_by_model":{"m1":{"cache_hit_ratio":0.16666666666666666,"total":10}}}]],"series_len":29,"tokens":{"by_backend":{"claude":{"cache_hit_ratio":0.1891891891891892,"cache_read":21,"cache_write":6,"input":117,"jobs":3,"output":14,"uncached_input":90},"codex":{"cache_hit_ratio":0.375,"cache_read":30,"cache_write":0,"input":80,"jobs":2,"output":8,"uncached_input":50},"pi":{"cache_hit_ratio":0.2222222222222222,"cache_read":10,"cache_write":5,"input":50,"jobs":1,"output":5,"uncached_input":35}},"by_model":{"m1":{"cache_hit_ratio":0.1987179487179487,"cache_read":31,"cache_write":11,"input":167,"jobs":4,"output":19,"uncached_input":125},"m2":{"cache_hit_ratio":0.375,"cache_read":30,"cache_write":0,"input":80,"jobs":2,"output":8,"uncached_input":50}},"by_target":{"t1":{"cache_hit_ratio":0.1987179487179487,"cache_read":31,"cache_write":11,"input":167,"jobs":4,"output":19,"uncached_input":125},"t2":{"cache_hit_ratio":0.375,"cache_read":30,"cache_write":0,"input":80,"jobs":2,"output":8,"uncached_input":50}},"total":{"cache_hit_ratio":0.2584745762711864,"cache_read":61,"cache_write":11,"input":247,"jobs":6,"output":27,"uncached_input":175}},"work_delegated":{"breakdown":[{"agent":"review","jobs":1,"profile":"balanced","state":"succeeded","target":"t1"},{"agent":"review","jobs":1,"profile":"balanced","state":"cancelled","target":"t2"},{"agent":"worker","jobs":3,"profile":"balanced","state":"succeeded","target":"t1"},{"agent":"worker","jobs":1,"profile":"balanced","state":"failed","target":"t2"}],"by_agent":{"review":{"cancelled":1,"succeeded":1},"worker":{"failed":1,"succeeded":3}},"by_state":{"cancelled":1,"failed":1,"succeeded":4},"daily":{"2026-01-05":{"failed":0,"succeeded":1},"2026-01-08":{"failed":1,"succeeded":0},"2026-01-10":{"failed":0,"succeeded":3}},"success_rate":0.8,"worker_hours":1.2497219444444445}}}"#;

    #[tokio::test]
    async fn rolling_windows_with_non_utc_offsets_match_the_python_values() {
        let harness = empty_db().await;
        for row in serde_json::from_str::<Vec<Value>>(GOLDEN_ROWS).unwrap() {
            let text = |key: &str| row[key].as_str().unwrap().to_owned();
            let tokens: Vec<Option<i64>> = row["tok"]
                .as_array()
                .unwrap()
                .iter()
                .map(Value::as_i64)
                .collect();
            add_state_job(&harness, &text("id"), &text("state"), &text("finished")).await;
            exec(
                db(&harness),
                "UPDATE jobs SET agent = ? WHERE id = ?",
                params![text("agent"), text("id")],
            )
            .await;
            exec(
                db(&harness),
                "INSERT INTO attempts(job_id, seq, reason, target, backend, model, state, started_at, finished_at, duration_ms, \
                 tok_input, tok_output, tok_cache_read, tok_cache_write, new_session) VALUES (?, 1, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    text("id"), text("reason"), text("target"), text("backend"), text("model"), text("state"),
                    text("started"), text("finished"), row["dur"].as_i64(), tokens[0], tokens[1], tokens[2], tokens[3],
                    row["ns"].as_i64()
                ],
            ).await;
        }
        let expected: Value = serde_json::from_str(GOLDEN).unwrap();
        for (days, offset) in [(1, 120), (7, 120), (7, -60), (7, 330), (30, 330)] {
            let result = stats(&harness, days, offset, "2026-01-10T12:00:00+00:00").await;
            let series = result["series"].as_array().unwrap();
            let mut summary = result.as_object().unwrap().clone();
            summary.remove("series");
            summary.insert("series_len".into(), json!(series.len()));
            summary.insert("first_start_s".into(), series[0]["start_s"].clone());
            summary.insert(
                "last_start_s".into(),
                series[series.len() - 1]["start_s"].clone(),
            );
            let nonempty: Vec<Value> = series
                .iter()
                .enumerate()
                .filter(|(_, entry)| **entry != empty_bucket(entry["start_s"].as_i64().unwrap()))
                .map(|(index, entry)| json!([index, entry]))
                .collect();
            summary.insert("nonempty".into(), Value::Array(nonempty));
            assert_eq!(
                Value::Object(summary),
                expected[format!("{days}:{offset}")],
                "{days} days, offset {offset}"
            );
        }
    }

    // ---- the route ---------------------------------------------------------------------------------------------

    #[tokio::test]
    async fn the_stats_route_answers_the_default_window_and_counts_a_host_job() {
        let fixture = Fixture::start().await;
        let reply = fixture.get("/dashboard/api/stats").await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        assert_eq!(reply.header("cache-control"), Some("no-store"));
        let body = json_of(&reply);
        assert_eq!(
            (&body["days"], &body["bucket_s"]),
            (&json!(7), &json!(21600))
        );
        let mut keys: Vec<&str> = body
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "bucket_s",
                "days",
                "failover_saves",
                "new_sessions",
                "series",
                "tokens",
                "work_delegated"
            ]
        );
        assert_eq!(body["work_delegated"]["by_state"], json!({}));

        fixture.running_job("host-job").await;
        let now = chrono_like_now();
        exec(
            &fixture.harness.runtime.database,
            "UPDATE jobs SET state='succeeded', owner='host', finished_at=? WHERE id='host-job'",
            params![now],
        )
        .await;
        let body = json_of(
            &fixture
                .get("/dashboard/api/stats?days=1&tz_offset_minutes=330")
                .await,
        );
        assert_eq!(body["work_delegated"]["by_state"], json!({"succeeded": 1}));
        assert_eq!(body["tokens"]["total"]["jobs"], 0);
        assert_eq!(body["failover_saves"]["attempts_by_reason"], json!({}));
    }

    fn chrono_like_now() -> String {
        Moment::now().isoformat()
    }

    #[tokio::test]
    async fn the_stats_route_rejects_bad_days_and_offsets() {
        let fixture = Fixture::start().await;
        for query in [
            "days=2", "days=x", "days=", "days=7.0", "days=0", "days=366",
        ] {
            let reply = fixture.get(&format!("/dashboard/api/stats?{query}")).await;
            assert_error(
                &reply,
                400,
                "invalid_request",
                "days must be one of 1, 7, 30, or 365",
            );
        }
        for query in [
            "tz_offset_minutes=x",
            "tz_offset_minutes=",
            "tz_offset_minutes=1.5",
        ] {
            let reply = fixture.get(&format!("/dashboard/api/stats?{query}")).await;
            assert_error(
                &reply,
                400,
                "invalid_request",
                "tz_offset_minutes must be an integer",
            );
        }
        for query in ["tz_offset_minutes=1441", "tz_offset_minutes=-1441"] {
            let reply = fixture.get(&format!("/dashboard/api/stats?{query}")).await;
            assert_error(
                &reply,
                400,
                "invalid_request",
                "tz_offset_minutes must be an integer between -1440 and 1440",
            );
        }
        for days in [1, 7, 30, 365] {
            let reply = fixture
                .get(&format!(
                    "/dashboard/api/stats?days={days}&tz_offset_minutes=-1440"
                ))
                .await;
            assert_eq!(reply.status, 200, "{days}");
        }
    }
}
