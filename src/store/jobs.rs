//! How far each transcript has been read, and the queue of what was read and not
//! yet extracted.

use super::{Store, now};
use rusqlite::types::Value;
use rusqlite::{OptionalExtension, params, params_from_iter};
use serde::Serialize;

/// How far a transcript file has been read. `inode` catches the file being
/// replaced or truncated underneath us, which would otherwise make the offset
/// point into the middle of unrelated bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub inode: Option<i64>,
    pub offset: u64,
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Job {
    pub id: i64,
    pub kind: String,
    pub payload: serde_json::Value,
    pub status: String,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub created_at: i64,
}

impl Store {
    // ---- ingest cursors --------------------------------------------------
    // One row per transcript file: how far we have read, and which file it was.

    /// Follow a transcript from its end because what is in it is history the
    /// user has not agreed to share, and remember where that history ends.
    pub fn park_cursor(&self, path: &str, c: &Cursor) -> rusqlite::Result<()> {
        self.set_cursor(path, c)?;
        self.conn.execute(
            "UPDATE ingest_cursors SET history_end = ?2 WHERE path = ?1",
            params![path, c.offset as i64],
        )?;
        Ok(())
    }

    /// Transcripts holding history not yet distilled, and where it ends.
    pub fn parked_history(&self) -> rusqlite::Result<Vec<(String, u64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT path, history_end FROM ingest_cursors WHERE history_end IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?;
        rows.collect()
    }

    /// The history in this transcript has been queued.
    pub fn clear_history_end(&self, path: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE ingest_cursors SET history_end = NULL WHERE path = ?1",
            [path],
        )?;
        Ok(())
    }

    /// Move a cursor to another key: the same file, spelled differently.
    pub fn rename_cursor(&self, from: &str, to: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE ingest_cursors SET path = ?2 WHERE path = ?1",
            params![from, to],
        )?;
        Ok(())
    }

    pub fn cursor(&self, path: &str) -> rusqlite::Result<Option<Cursor>> {
        self.conn
            .query_row(
                "SELECT inode, offset, session_id FROM ingest_cursors WHERE path=?1",
                [path],
                |r| {
                    Ok(Cursor {
                        inode: r.get(0)?,
                        offset: r.get::<_, i64>(1)? as u64,
                        session_id: r.get(2)?,
                    })
                },
            )
            .optional()
    }

    pub fn set_cursor(&self, path: &str, c: &Cursor) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO ingest_cursors (path, inode, offset, session_id, updated_at) \
             VALUES (?1,?2,?3,?4,?5) \
             ON CONFLICT(path) DO UPDATE SET inode=?2, offset=?3, session_id=?4, updated_at=?5",
            params![path, c.inode, c.offset as i64, c.session_id, now()],
        )?;
        Ok(())
    }

    /// Files we are following, oldest touch first.
    pub fn cursors(&self) -> rusqlite::Result<Vec<(String, Cursor, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT path, inode, offset, session_id, updated_at FROM ingest_cursors \
             ORDER BY updated_at",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                Cursor {
                    inode: r.get(1)?,
                    offset: r.get::<_, i64>(2)? as u64,
                    session_id: r.get(3)?,
                },
                r.get::<_, i64>(4)?,
            ))
        })?;
        rows.collect()
    }

    // ---- job queue -------------------------------------------------------

    pub fn enqueue(&self, kind: &str, payload: &serde_json::Value) -> rusqlite::Result<i64> {
        self.enqueue_after(kind, payload, None)
    }

    /// `enqueue`, not to be claimed before `run_after` (unix seconds).
    pub fn enqueue_after(
        &self,
        kind: &str,
        payload: &serde_json::Value,
        run_after: Option<i64>,
    ) -> rusqlite::Result<i64> {
        let ts = now();
        self.conn.execute(
            "INSERT INTO jobs (kind, payload, status, created_at, updated_at, run_after) \
             VALUES (?1, ?2, 'queued', ?3, ?3, ?4)",
            params![kind, payload.to_string(), ts, run_after],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Take the next due job of a kind and mark it running.
    ///
    /// Claiming and counting the attempt in one statement means a crash mid-job
    /// cannot produce an infinite retry: the attempt is already recorded.
    pub fn claim_job(&self, kind: &str) -> rusqlite::Result<Option<Job>> {
        self.conn
            .query_row(
                "UPDATE jobs SET status='running', attempts=attempts+1, updated_at=?1 \
                 WHERE id = (SELECT id FROM jobs WHERE kind=?2 AND status='queued' \
                             AND (run_after IS NULL OR run_after <= ?1) ORDER BY id LIMIT 1) \
                 RETURNING id, kind, payload, status, attempts, last_error, created_at",
                params![now(), kind],
                |r| {
                    Ok(Job {
                        id: r.get(0)?,
                        kind: r.get(1)?,
                        payload: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                        status: r.get(3)?,
                        attempts: r.get(4)?,
                        last_error: r.get(5)?,
                        created_at: r.get(6)?,
                    })
                },
            )
            .optional()
    }

    /// Take the queued jobs of one session that are read together: a run of
    /// them in the order they were said, up to `most` characters, marked
    /// running. Empty when no session is due.
    ///
    /// A session is due once `most` characters of it are queued, or once
    /// nothing was said in it for `quiet` seconds. A job that says no time
    /// waits for nothing. "Session" here is one transcript, session and
    /// project: what is taken together becomes memories of one project.
    ///
    /// Jobs that share a call share its fate, so they also share its count:
    /// all take the highest number of tries and deferrals among them, and
    /// from then on back off, return and park at the same moment.
    pub fn claim_stretch(&self, kind: &str, most: usize, quiet: i64) -> rusqlite::Result<Vec<Job>> {
        let ts = now();
        let tx = self.conn.unchecked_transaction()?;
        let first: Option<i64> = tx
            .query_row(
                "WITH q AS (SELECT id, run_after IS NULL OR run_after <= ?2 AS due, \
                     payload->>'$.path' AS path, payload->>'$.session_id' AS session, \
                     payload->>'$.project' AS project, \
                     COALESCE(payload->>'$.chars', 0) AS chars, \
                     MIN(COALESCE(payload->>'$.said_at', 0), created_at) AS said \
                   FROM jobs WHERE kind = ?1 AND status = 'queued') \
                 SELECT MIN(CASE WHEN due THEN id END) FROM q \
                 GROUP BY path, session, project \
                 HAVING SUM(due * chars) >= ?3 OR (MAX(due) AND MAX(said) <= ?2 - ?4) \
                 ORDER BY 1 LIMIT 1",
                params![kind, ts, most as i64, quiet],
                |r| r.get(0),
            )
            .optional()?;
        let Some(first) = first else {
            return Ok(Vec::new());
        };
        let (mut jobs, mut deferrals, mut chars) = (Vec::new(), 0, 0);
        {
            let mut stmt = tx.prepare(
                "SELECT j.id, j.kind, j.payload, j.attempts, j.last_error, j.created_at, \
                   j.deferrals, COALESCE(j.payload->>'$.chars', 0) \
                 FROM jobs j JOIN jobs f ON f.id = ?1 \
                 WHERE j.kind = f.kind AND j.status = 'queued' \
                   AND (j.run_after IS NULL OR j.run_after <= ?2) \
                   AND j.payload->>'$.path' IS f.payload->>'$.path' \
                   AND j.payload->>'$.session_id' IS f.payload->>'$.session_id' \
                   AND j.payload->>'$.project' IS f.payload->>'$.project' \
                 ORDER BY j.payload->>'$.start', j.id",
            )?;
            let mut rows = stmt.query(params![first, ts])?;
            while let Some(r) = rows.next()? {
                let more = r.get::<_, i64>(7)? as usize;
                if !jobs.is_empty() && chars + more > most {
                    break;
                }
                chars += more;
                deferrals = deferrals.max(r.get::<_, i64>(6)?);
                jobs.push(Job {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    payload: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                    status: "running".into(),
                    attempts: r.get(3)?,
                    last_error: r.get(4)?,
                    created_at: r.get(5)?,
                });
            }
        }
        // Counted with the claim, so a crash mid-call cannot retry for ever.
        let attempts = jobs.iter().map(|j| j.attempts).max().unwrap_or(0) + 1;
        for job in &mut jobs {
            job.attempts = attempts;
            tx.execute(
                "UPDATE jobs SET status='running', attempts=?2, deferrals=?3, updated_at=?4 \
                 WHERE id=?1",
                params![job.id, attempts, deferrals, ts],
            )?;
        }
        tx.commit()?;
        Ok(jobs)
    }

    /// Do one thing to every job of a stretch, or to none of them.
    pub fn for_each_job(
        &self,
        jobs: &[Job],
        each: impl Fn(&Self, i64) -> rusqlite::Result<()>,
    ) -> rusqlite::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for job in jobs {
            each(self, job.id)?;
        }
        tx.commit()
    }

    /// How many jobs of a kind are due right now.
    pub fn due_jobs(&self, kind: &str) -> rusqlite::Result<i64> {
        self.conn.query_row(
            "SELECT COUNT(*) FROM jobs WHERE kind=?1 AND status='queued' \
             AND (run_after IS NULL OR run_after <= ?2)",
            params![kind, now()],
            |r| r.get(0),
        )
    }

    /// Forget finished jobs after `older_than` seconds: a job's range is
    /// kept on the memories it produced, and a queue that only grows makes
    /// every claim slower.
    pub fn prune_done_jobs(&self, older_than: i64) -> rusqlite::Result<usize> {
        self.conn.execute(
            "DELETE FROM jobs WHERE status='done' AND updated_at < ?1",
            [now() - older_than],
        )
    }

    /// Put back every job a previous process was in the middle of.
    ///
    /// A job is marked running when claimed. A daemon stopped mid-call — the
    /// restart after `delias setup`, a reboot, a crash — left it running for
    /// good, and since its cursor had already moved on, that stretch of the
    /// conversation was never extracted. The interruption is the daemon's,
    /// not the job's, so it gives the attempt back: a restart that fixes a
    /// key must not park the job it should rescue. It counts as a deferral,
    /// so a job that takes the daemon down every time still ends parked.
    pub fn requeue_interrupted(
        &self,
        max_deferrals: i64,
        stale_after: i64,
    ) -> rusqlite::Result<usize> {
        self.conn.execute(
            "UPDATE jobs SET \
               status = CASE WHEN deferrals + 1 >= ?2 THEN 'error' ELSE 'queued' END, \
               last_error = CASE WHEN deferrals + 1 >= ?2 \
                 THEN 'stopped by a daemon shutdown ' || (deferrals + 1) || ' times; parked' \
                 ELSE last_error END, \
               attempts = MAX(attempts - 1, 0), deferrals = deferrals + 1, updated_at = ?1 \
             WHERE status='running' AND updated_at <= ?1 - ?3",
            params![now(), max_deferrals, stale_after],
        )
    }

    /// Put a job back without spending an attempt: the network or the
    /// provider was down, which says nothing about the job itself. The wait
    /// doubles from five minutes to 80, and after `max_deferrals` — about a
    /// day of trying — the job is parked with the last error, so a failure
    /// that will repeat forever (a local server that runs out of memory on
    /// this batch) ends where the user can see it.
    pub fn defer_job(&self, id: i64, error: &str, max_deferrals: i64) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE jobs SET \
               status = CASE WHEN deferrals + 1 >= ?4 THEN 'error' ELSE 'queued' END, \
               last_error = CASE WHEN deferrals + 1 >= ?4 \
                 THEN 'gave up after ' || (deferrals + 1) || ' tries over about a day: ' || ?2 \
                 ELSE ?2 END, \
               attempts = MAX(attempts - 1, 0), deferrals = deferrals + 1, \
               run_after = ?3 + 300 * (1 << MIN(deferrals, 4)), updated_at = ?3 \
             WHERE id=?1",
            params![id, error, now(), max_deferrals],
        )?;
        Ok(())
    }

    /// Put a claimed job back exactly as it was, or every claimed one: it
    /// never got an answer.
    pub fn unclaim_jobs(&self, id: Option<i64>) -> rusqlite::Result<usize> {
        self.conn.execute(
            "UPDATE jobs SET status='queued', attempts=MAX(attempts - 1, 0), updated_at=?2 \
             WHERE status='running' AND (?1 IS NULL OR id=?1)",
            params![id, now()],
        )
    }

    /// As if a job had waited out its time and its session gone quiet.
    #[cfg(test)]
    pub fn make_jobs_due(&self) {
        self.conn
            .execute(
                "UPDATE jobs SET run_after=NULL, created_at=created_at - 7200",
                [],
            )
            .unwrap();
    }

    pub fn finish_job(&self, id: i64, error: Option<&str>) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE jobs SET status='done', last_error=?2, updated_at=?3 WHERE id=?1",
            params![id, error, now()],
        )?;
        Ok(())
    }

    /// Mark done, in one transaction, every queued job of a kind whose
    /// payload `pick` selects. Returns how many.
    pub fn finish_queued_where(
        &mut self,
        kind: &str,
        error: &str,
        pick: impl Fn(&serde_json::Value) -> bool,
    ) -> rusqlite::Result<usize> {
        let tx = self.conn.transaction()?;
        let ids = {
            let mut stmt =
                tx.prepare("SELECT id, payload FROM jobs WHERE kind=?1 AND status='queued'")?;
            let rows = stmt.query_map([kind], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?;
            let mut ids = Vec::new();
            for row in rows {
                let (id, payload) = row?;
                if pick(&serde_json::from_str(&payload).unwrap_or_default()) {
                    ids.push(id);
                }
            }
            ids
        };
        let ts = now();
        for id in &ids {
            tx.execute(
                "UPDATE jobs SET status='done', last_error=?2, updated_at=?3 WHERE id=?1",
                params![id, error, ts],
            )?;
        }
        tx.commit()?;
        Ok(ids.len())
    }

    /// Push a failed job back onto the queue with exponential backoff, or park
    /// it as an error once it has had enough tries.
    pub fn fail_job(&self, id: i64, error: &str, give_up: bool) -> rusqlite::Result<()> {
        let attempts: i64 =
            self.conn
                .query_row("SELECT attempts FROM jobs WHERE id=?1", [id], |r| r.get(0))?;
        let backoff = 60 * 2i64.saturating_pow(attempts.clamp(0, 8) as u32);
        self.conn.execute(
            "UPDATE jobs SET status=?2, last_error=?3, run_after=?4, updated_at=?5 WHERE id=?1",
            params![
                id,
                if give_up { "error" } else { "queued" },
                error,
                now() + backoff,
                now()
            ],
        )?;
        Ok(())
    }

    /// Put a parked job back in the queue, clearing its backoff, with every
    /// other parked one of its transcript: they were read, and parked, as one
    /// stretch (`claim_stretch`).
    pub fn retry_job(&self, id: i64) -> rusqlite::Result<bool> {
        let n = self.conn.execute(
            "WITH retried AS MATERIALIZED (SELECT id, kind, payload->>'$.path' AS path \
               FROM jobs WHERE id=?1 AND status='error') \
             UPDATE jobs SET status='queued', attempts=0, deferrals=0, run_after=NULL, updated_at=?2 \
             FROM retried r \
             WHERE jobs.status='error' AND jobs.kind=r.kind \
               AND (jobs.id=r.id OR jobs.payload->>'$.path' = r.path)",
            params![id, now()],
        )?;
        Ok(n > 0)
    }

    /// The extraction jobs. Only those: every one has its twin for the
    /// archive, over the same bytes, which costs nothing and asks nothing of
    /// anyone (`archive::counts` has them).
    pub fn jobs(&self, status: Option<&str>, limit: i64) -> rusqlite::Result<Vec<Job>> {
        let mut sql = String::from(
            "SELECT id, kind, payload, status, attempts, last_error, created_at FROM jobs \
             WHERE kind = 'extract'",
        );
        let mut args: Vec<Value> = Vec::new();
        if let Some(s) = status {
            sql.push_str(" AND status = ?");
            args.push(Value::Text(s.into()));
        }
        sql.push_str(" ORDER BY id LIMIT ?");
        args.push(Value::Integer(limit.clamp(1, 1000)));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args.iter()), |r| {
            Ok(Job {
                id: r.get(0)?,
                kind: r.get(1)?,
                payload: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                status: r.get(3)?,
                attempts: r.get(4)?,
                last_error: r.get(5)?,
                created_at: r.get(6)?,
            })
        })?;
        rows.collect()
    }
}
