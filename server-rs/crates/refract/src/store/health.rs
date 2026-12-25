//! Port of `server/src/refract/store/health.py`: per-target circuit-breaker state.

use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Transaction, named_params};

use crate::config::inspection::iso_utc;
use crate::config::utc_now;

/// The circuit-breaker row of one target. A target without a row reads as all zero and empty values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetHealth {
    pub target_id: String,
    pub consecutive_failures: i64,
    pub circuit_open_until: String,
    pub last_success_at: String,
    pub cooldown_s: i64,
    pub probe_job_id: String,
}

/// The options of `record_failure` with the Python defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureOptions<'a> {
    pub threshold: i64,
    pub base_cooldown_s: i64,
    pub max_cooldown_s: i64,
    pub failed_probe: bool,
    pub immediate: bool,
    /// Makes the probe clear ownership-aware: another job's probe is kept. None clears it always.
    pub job_id: Option<&'a str>,
}

impl Default for FailureOptions<'_> {
    fn default() -> Self {
        FailureOptions {
            threshold: 3,
            base_cooldown_s: 60,
            max_cooldown_s: 900,
            failed_probe: false,
            immediate: false,
            job_id: None,
        }
    }
}

pub fn get(connection: &Connection, target_id: &str) -> rusqlite::Result<TargetHealth> {
    let row = connection
        .query_row(
            "SELECT target_id, consecutive_failures, circuit_open_until, last_success_at, cooldown_s, probe_job_id \
             FROM target_health WHERE target_id=?1",
            [target_id],
            |row| {
                Ok(TargetHealth {
                    target_id: row.get(0)?,
                    consecutive_failures: row.get(1)?,
                    circuit_open_until: row.get(2)?,
                    last_success_at: row.get(3)?,
                    cooldown_s: row.get(4)?,
                    probe_job_id: row.get(5)?,
                })
            },
        )
        .optional()?;
    Ok(row.unwrap_or_else(|| TargetHealth {
        target_id: target_id.to_string(),
        consecutive_failures: 0,
        circuit_open_until: String::new(),
        last_success_at: String::new(),
        cooldown_s: 0,
        probe_job_id: String::new(),
    }))
}

pub fn claim_probe(
    transaction: &Transaction,
    target_id: &str,
    job_id: &str,
    now: &str,
) -> rusqlite::Result<bool> {
    let changed = transaction.execute(
        "UPDATE target_health SET probe_job_id=:job WHERE target_id=:key AND circuit_open_until<>'' \
         AND circuit_open_until<=:now AND probe_job_id=''",
        named_params! {":job": job_id, ":key": target_id, ":now": now},
    )?;
    Ok(changed == 1)
}

/// Release the probe of `target_id`. A non-empty `job_id` releases it only when that job holds it.
pub fn release_probe(
    transaction: &Transaction,
    target_id: &str,
    job_id: &str,
) -> rusqlite::Result<()> {
    if job_id.is_empty() {
        transaction.execute(
            "UPDATE target_health SET probe_job_id='' WHERE target_id=?1",
            [target_id],
        )?;
    } else {
        transaction.execute(
            "UPDATE target_health SET probe_job_id='' WHERE target_id=?1 AND probe_job_id=?2",
            [target_id, job_id],
        )?;
    }
    Ok(())
}

pub fn release_job_probes(transaction: &Transaction, job_id: &str) -> rusqlite::Result<()> {
    transaction.execute(
        "UPDATE target_health SET probe_job_id='' WHERE probe_job_id=?1",
        [job_id],
    )?;
    Ok(())
}

pub fn reset_orphaned_probes(
    transaction: &Transaction,
    now: Option<&str>,
) -> rusqlite::Result<usize> {
    let now = match now {
        Some(now) if !now.is_empty() => now.to_string(),
        _ => utc_now(),
    };
    transaction.execute(
        "UPDATE target_health SET probe_job_id='', circuit_open_until=?1 WHERE probe_job_id<>''",
        [now],
    )
}

/// Record a success. `job_id` makes the probe clear ownership-aware: another job's probe is kept. None clears it always.
pub fn record_success(
    transaction: &Transaction,
    target_id: &str,
    base_cooldown_s: i64,
    job_id: Option<&str>,
) -> rusqlite::Result<()> {
    transaction.execute(
        "INSERT INTO target_health(target_id, consecutive_failures, circuit_open_until, last_success_at, cooldown_s, probe_job_id) \
         VALUES (:id, 0, '', :now, :cooldown, '') \
         ON CONFLICT(target_id) DO UPDATE SET consecutive_failures=0, circuit_open_until='', \
         last_success_at=excluded.last_success_at, cooldown_s=excluded.cooldown_s, \
         probe_job_id=CASE WHEN :all OR target_health.probe_job_id IN ('', :job) THEN '' ELSE target_health.probe_job_id END",
        named_params! {
            ":id": target_id,
            ":now": utc_now(),
            ":cooldown": base_cooldown_s,
            ":job": job_id.unwrap_or(""),
            ":all": job_id.is_none(),
        },
    )?;
    Ok(())
}

/// The UTC time `seconds` from now, in the format of Python `datetime.isoformat()`.
fn utc_after(seconds: i64) -> String {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    iso_utc(elapsed.as_secs() as i64 + seconds, elapsed.subsec_micros())
}

/// Record a failure and return the new count of consecutive failures.
///
/// The circuit opens when the count reaches `threshold`, or at once for an immediate or failed probe. A failed probe
/// doubles the cooldown up to `max_cooldown_s`.
pub fn record_failure(
    transaction: &Transaction,
    target_id: &str,
    circuit_open_until: &str,
    options: &FailureOptions<'_>,
) -> rusqlite::Result<i64> {
    let row: Option<(i64, Option<i64>)> = transaction
        .query_row(
            "SELECT consecutive_failures, cooldown_s FROM target_health WHERE target_id=?1",
            [target_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let failures = row.map_or(0, |(failures, _)| failures) + 1;
    let mut cooldown = row.and_then(|(_, cooldown)| cooldown).unwrap_or(0);
    if cooldown == 0 {
        cooldown = options.base_cooldown_s;
    }
    if options.failed_probe {
        cooldown = options.max_cooldown_s.min(cooldown * 2);
    }
    let opened = options.immediate || options.failed_probe || failures >= options.threshold;
    let until = if !circuit_open_until.is_empty() {
        circuit_open_until.to_string()
    } else if opened {
        utc_after(cooldown)
    } else {
        String::new()
    };
    transaction.execute(
        "INSERT INTO target_health(target_id, consecutive_failures, circuit_open_until, cooldown_s, probe_job_id) \
         VALUES (:id, :failures, :until, :cooldown, '') \
         ON CONFLICT(target_id) DO UPDATE SET consecutive_failures=excluded.consecutive_failures, \
         circuit_open_until=excluded.circuit_open_until, cooldown_s=excluded.cooldown_s, \
         probe_job_id=CASE WHEN :all OR target_health.probe_job_id IN ('', :job) THEN '' ELSE target_health.probe_job_id END",
        named_params! {
            ":id": target_id,
            ":failures": failures,
            ":until": until,
            ":cooldown": cooldown,
            ":job": options.job_id.unwrap_or(""),
            ":all": options.job_id.is_none(),
        },
    )?;
    Ok(failures)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::store::Database;

    const EXPIRED: &str = "2000-01-01T00:00:00+00:00";
    const NOW: &str = "2026-01-01T00:00:00+00:00";

    fn open(dir: &tempfile::TempDir) -> Database {
        Database::open(&dir.path().join("refract.db")).unwrap()
    }

    async fn health(db: &Database, target: &str) -> TargetHealth {
        let target = target.to_string();
        db.read(move |connection| get(connection, &target))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn an_unknown_target_reads_as_all_zero() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        assert_eq!(
            health(&db, "none").await,
            TargetHealth {
                target_id: "none".to_string(),
                consecutive_failures: 0,
                circuit_open_until: String::new(),
                last_success_at: String::new(),
                cooldown_s: 0,
                probe_job_id: String::new(),
            }
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_probe_claim_is_atomic_and_the_failure_cooldown_caps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        let db = Database::open(&path).unwrap();
        db.write(|tx| {
            tx.execute(
                "INSERT INTO target_health(target_id,circuit_open_until,cooldown_s) VALUES ('t',?1,60)",
                [EXPIRED],
            )
        })
        .await
        .unwrap();
        db.close();

        let mut claims = Vec::new();
        for job in 0..20 {
            let path = path.clone();
            claims.push(tokio::spawn(async move {
                let db = Database::open(&path).unwrap();
                let won = db
                    .write(move |tx| claim_probe(tx, "t", &job.to_string(), NOW))
                    .await
                    .unwrap();
                db.close();
                won
            }));
        }
        let mut won = 0;
        for claim in claims {
            won += usize::from(claim.await.unwrap());
        }
        assert_eq!(won, 1);

        let db = Database::open(&path).unwrap();
        let holder = health(&db, "t").await.probe_job_id;
        assert!(
            (0..20).any(|job| job.to_string() == holder),
            "holder {holder:?}"
        );
        let options = FailureOptions {
            threshold: 3,
            base_cooldown_s: 60,
            max_cooldown_s: 100,
            failed_probe: true,
            ..FailureOptions::default()
        };
        db.write(move |tx| record_failure(tx, "t", "", &options))
            .await
            .unwrap();
        assert_eq!(health(&db, "t").await.cooldown_s, 100);
        db.write(|tx| record_success(tx, "t", 60, None))
            .await
            .unwrap();
        let after = health(&db, "t").await;
        assert_eq!(after.consecutive_failures, 0);
        assert_eq!(after.circuit_open_until, "");
        assert_eq!(after.probe_job_id, "");
        assert_eq!(after.cooldown_s, 60);
        assert!(!after.last_success_at.is_empty());
    }

    #[tokio::test]
    async fn the_failure_threshold_and_an_immediate_failure_open_the_circuit() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        let options = FailureOptions {
            max_cooldown_s: 300,
            ..FailureOptions::default()
        };
        for _ in 0..2 {
            let options = options.clone();
            let failures = db
                .write(move |tx| record_failure(tx, "retry", "", &options))
                .await
                .unwrap();
            assert!(failures < 3);
        }
        assert_eq!(health(&db, "retry").await.circuit_open_until, "");
        let third = options.clone();
        db.write(move |tx| record_failure(tx, "retry", "", &third))
            .await
            .unwrap();
        let until = health(&db, "retry").await.circuit_open_until;
        assert!(
            until.ends_with("+00:00") && until.as_str() > utc_now().as_str(),
            "{until}"
        );
        let immediate = FailureOptions {
            immediate: true,
            ..options
        };
        db.write(move |tx| record_failure(tx, "fatal", "", &immediate))
            .await
            .unwrap();
        assert!(!health(&db, "fatal").await.circuit_open_until.is_empty());
    }

    #[tokio::test]
    async fn an_explicit_open_until_is_kept_and_a_failed_probe_doubles_the_cooldown() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        let first = FailureOptions {
            failed_probe: true,
            ..FailureOptions::default()
        };
        db.write(move |tx| record_failure(tx, "t", "2031-01-01T00:00:00+00:00", &first))
            .await
            .unwrap();
        let state = health(&db, "t").await;
        assert_eq!(state.circuit_open_until, "2031-01-01T00:00:00+00:00");
        assert_eq!(state.cooldown_s, 120);
        assert_eq!(state.consecutive_failures, 1);
    }

    #[tokio::test]
    async fn probe_releases_and_clears_respect_the_owning_job() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(open(&dir));
        let seed = |id: &'static str, job: &'static str| {
            let db = Arc::clone(&db);
            async move {
                db.write(move |tx| {
                    tx.execute(
                        "INSERT INTO target_health(target_id, circuit_open_until, probe_job_id) VALUES (?1, ?2, ?3)",
                        [id, EXPIRED, job],
                    )
                })
                .await
                .unwrap();
            }
        };
        seed("a", "job-1").await;
        seed("b", "job-1").await;
        db.write(|tx| release_probe(tx, "a", "job-2"))
            .await
            .unwrap();
        assert_eq!(health(&db, "a").await.probe_job_id, "job-1");
        db.write(|tx| release_probe(tx, "a", "job-1"))
            .await
            .unwrap();
        assert_eq!(health(&db, "a").await.probe_job_id, "");
        db.write(|tx| record_success(tx, "b", 60, Some("job-2")))
            .await
            .unwrap();
        assert_eq!(health(&db, "b").await.probe_job_id, "job-1");
        db.write(|tx| record_success(tx, "b", 60, Some("job-1")))
            .await
            .unwrap();
        assert_eq!(health(&db, "b").await.probe_job_id, "");
        seed("c", "job-3").await;
        seed("d", "job-3").await;
        db.write(|tx| release_job_probes(tx, "job-3"))
            .await
            .unwrap();
        assert_eq!(health(&db, "c").await.probe_job_id, "");
        seed("e", "job-4").await;
        let reset = db
            .write(|tx| reset_orphaned_probes(tx, Some("2026-02-02T00:00:00+00:00")))
            .await
            .unwrap();
        assert_eq!(reset, 1);
        let state = health(&db, "e").await;
        assert_eq!(state.probe_job_id, "");
        assert_eq!(state.circuit_open_until, "2026-02-02T00:00:00+00:00");
    }
}
