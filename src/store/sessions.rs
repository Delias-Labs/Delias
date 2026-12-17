//! What a session is to the store: its mode and when that changed, the label its
//! memories get, what it is shown, and forgetting it whole.

use super::pins::rewords_key;
use super::{
    NewMemory, PERSON, RETOLD, RETOLD_CANDIDATE, Scopes, Store, bring_back, chain_rows,
    indexed_row, now, now_ms,
};
use crate::mode::{
    Choice, LAST_PROMPT, MODE_LOG, MODES_USED, Mode, PROMPT_SLACK_MS, SESSION_MODE, SessionMode,
    Who,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params};

/// Meta, per session: when it was discarded.
pub const DISCARDED: &str = "discarded:";

impl Store {
    /// The sessions whose id starts with `prefix`, and how many active
    /// memories each holds; one whose words are only in the archive is there
    /// with none. The dashboard shows ids cut to eight characters,
    /// so that is what people will type.
    pub fn sessions_like(&self, prefix: &str) -> rusqlite::Result<Vec<(String, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT session_id, SUM(n) FROM ( \
               SELECT session_id, status='active' AS n FROM memories \
               UNION ALL SELECT DISTINCT session_id, 0 FROM passages) \
             WHERE substr(session_id, 1, length(?1)) = ?1 GROUP BY session_id",
        )?;
        stmt.query_map([prefix], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    }

    /// Forget everything one session saved — a fork that tried an idea and
    /// was dropped, say — and give back what it replaced.
    ///
    /// A memory from the session that superseded one from elsewhere is the
    /// branch overruling the trunk; discarding the branch undoes that, so the
    /// older memory is active again — found by walking back through the
    /// branch's own drafts, since a branch that changed its mind twice holds
    /// the trunk's fact two links down. Only a memory that was current and
    /// then replaced comes back: one filed straight into history as an older
    /// statement was inserted after what it sits under, and never was
    /// current. Soft, like `forget`: nothing is deleted, and the rows keep
    /// their session.
    ///
    /// The session is remembered as discarded, so what is still queued from
    /// it, and whatever its agent saves after this, does not put it back.
    ///
    /// Returns (forgotten, restored).
    pub fn forget_session(&mut self, session: &str) -> rusqlite::Result<(usize, usize)> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
            params![format!("{DISCARDED}{session}"), now().to_string()],
        )?;
        // What the user typed there is no longer something they said before.
        tx.execute("DELETE FROM user_sentences WHERE session=?1", [session])?;
        crate::archive::forget_session(&tx, session)?;
        let ids: Vec<String> = {
            let mut stmt =
                tx.prepare("SELECT id FROM memories WHERE session_id=?1 AND status='active'")?;
            stmt.query_map([session], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        let (mut forgotten, mut restored) = (0, 0);
        for id in &ids {
            restored += restore_replaced(&tx, id, session)?;
            if let Some(row) = indexed_row(&tx, id)? {
                tx.execute(
                    "UPDATE memories SET status='forgotten', updated_at=?1 WHERE id=?2",
                    params![now(), id],
                )?;
                row.unindex(&tx)?;
                forgotten += 1;
            }
        }
        tx.commit()?;
        Ok((forgotten, restored))
    }

    /// Was this session discarded? See `forget_session`.
    pub fn session_discarded(&self, session: &str) -> bool {
        self.meta_get(&format!("{DISCARDED}{session}"))
            .ok()
            .flatten()
            .is_some()
    }

    /// Was `who`'s session discarded, or any of those it may be in?
    pub fn who_discarded(&self, who: &Who) -> bool {
        who.session
            .iter()
            .chain(&who.among)
            .any(|s| self.session_discarded(s))
    }

    /// Is anything from `who`'s session kept? Not once it was discarded,
    /// nor while it is a no-record session; for a caller that may be in any
    /// of several sessions, only if every one of them keeps.
    pub fn keeps(&self, who: &Who) -> rusqlite::Result<bool> {
        if self.who_discarded(who) {
            return Ok(false);
        }
        Ok(self.mode_of(who)?.record)
    }

    /// The mode a session is in: the one chosen for it, else the one its
    /// environment asks for, else its parent's when it is a fork, else
    /// personal and recording, which is every session nobody chose for. A
    /// caller that may be in any of several sessions is in the strictest of
    /// their modes: work if any is, and recording only if all are.
    pub fn mode_of(&self, who: &Who) -> rusqlite::Result<SessionMode> {
        let hinted = who.hint.map(|c| SessionMode::DEFAULT.after(c));
        let Some(session) = who.session.as_deref() else {
            let mut strictest = hinted.unwrap_or(SessionMode::DEFAULT);
            for s in &who.among {
                let m = self.mode_of(&Who {
                    session: Some(s.clone()),
                    hint: who.hint,
                    among: Vec::new(),
                })?;
                if m.mode == Mode::Work {
                    strictest.mode = Mode::Work;
                }
                strictest.record &= m.record;
            }
            return Ok(strictest);
        };
        let chosen = |s: &str| -> rusqlite::Result<Option<SessionMode>> {
            Ok(self
                .meta_get(&format!("{SESSION_MODE}{s}"))?
                .as_deref()
                .and_then(SessionMode::from_stored))
        };
        if let Some(m) = chosen(session)?.or(hinted) {
            return Ok(m);
        }
        let parent = self.meta_get(&format!("{}{session}", crate::watcher::FORKED_FROM))?;
        Ok(match parent {
            Some(p) => chosen(&p)?.unwrap_or(SessionMode::DEFAULT),
            None => SessionMode::DEFAULT,
        })
    }

    /// Of the sessions someone chose a mode for: how many are work sessions
    /// that record, and how many record nothing.
    pub fn chosen_modes(&self) -> rusqlite::Result<(usize, usize)> {
        let mut q = self
            .conn
            .prepare("SELECT value FROM meta WHERE substr(key, 1, length(?1)) = ?1")?;
        let modes: Vec<SessionMode> = q
            .query_map([SESSION_MODE], |r| r.get::<_, String>(0))?
            .filter_map(|v| v.ok().as_deref().and_then(SessionMode::from_stored))
            .collect();
        Ok((
            modes
                .iter()
                .filter(|m| m.record && m.mode == Mode::Work)
                .count(),
            modes.iter().filter(|m| !m.record).count(),
        ))
    }

    /// How many memories `session` holds now: what its agent saved and what
    /// was extracted from it, less what was since replaced or forgotten.
    pub fn saved_in(&self, session: &str) -> rusqlite::Result<i64> {
        self.conn.query_row(SAVED_IN_SQL, [session], |r| r.get(0))
    }

    pub fn explain_saved_in(&self) -> rusqlite::Result<String> {
        self.explain(SAVED_IN_SQL, vec![Value::from("s".to_string())])
    }

    /// The label work memories carry: `work:<person>`, or `work:me` in a
    /// store nobody named. `setup --person` renames it with the rest.
    pub fn work_label(&self) -> rusqlite::Result<String> {
        Ok(format!(
            "work:{}",
            self.meta_get(PERSON)?.as_deref().unwrap_or("me")
        ))
    }

    /// The scopes a session in `who`'s mode is shown: every label for
    /// personal, as before; for work the work label and the pinned rules, so
    /// no other memory of a personal session reaches a work one.
    pub fn view_of(&self, who: &Who) -> rusqlite::Result<Scopes> {
        Ok(match self.mode_of(who)?.mode {
            Mode::Personal => Scopes::All,
            Mode::Work => Scopes::Work(self.work_label()?),
        })
    }

    /// What a writer in `mode` sets `NewMemory::scope` to: the work label,
    /// or nothing for personal, which takes the store's own label.
    pub fn label_for(&self, mode: Mode) -> rusqlite::Result<Option<String>> {
        match mode {
            Mode::Work => self.work_label().map(Some),
            Mode::Personal => Ok(None),
        }
    }

    /// What `who` writes is labelled: its session's mode decides. A caller
    /// that may be in any of several sessions saves work only when every one
    /// of them is a work session, and personal otherwise: a personal
    /// session's note never becomes work.
    pub fn label_of(&self, who: &Who) -> rusqlite::Result<Option<String>> {
        if who.session.is_none() && !who.among.is_empty() {
            for s in &who.among {
                let one = Who {
                    session: Some(s.clone()),
                    hint: who.hint,
                    among: Vec::new(),
                };
                if self.mode_of(&one)?.mode != Mode::Work {
                    return Ok(None);
                }
            }
        }
        self.label_for(self.mode_of(who)?.mode)
    }

    /// Put `session` in the mode the user chose. What it already saved keeps
    /// the label it was saved under: a memory keeps the mode of the stretch
    /// it was said in, and only `set_label`, a person's call, moves one.
    /// The switch is written to the session's mode log (`mode_at`) in the
    /// same transaction, so text extracted later is labelled by the mode it
    /// was said in, not the one the session has reached by then. Returns the
    /// new mode.
    pub fn set_session_mode(
        &mut self,
        session: &str,
        choice: Choice,
    ) -> rusqlite::Result<SessionMode> {
        self.switch_mode(session, choice, now_ms())
    }

    /// `set_session_mode`, asked for by the agent's own tool. The user's
    /// "don't record this: …" or "make this personal: …" is a line said
    /// before the agent calls the tool, so a switch toward keeping less (to
    /// off, or from work to personal) is logged from the session's last
    /// prompt (`note_prompt`), never later than now. One toward keeping
    /// more keeps its own time, so the line before it stays where it was
    /// said. A switch from `/delias:off`, the CLI or the dashboard keeps its
    /// own time: the line that asks holds nothing, or is not in the session
    /// at all.
    ///
    /// What the re-telling watch kept from those seconds goes with the
    /// switch (`forget_unrecorded`), and a decision model is asked about a
    /// line only once it is as old as a job's wait.
    /// Known limit: a line extracted, or asked about, in the seconds between
    /// the prompt and the tool call is kept or sent, which that wait
    /// (`watcher::SETTLE_SECS`) rules out unless the tool call comes later
    /// than that. So is a prompt whose
    /// line was written more than `PROMPT_SLACK_MS` before its hook ran (a
    /// message queued while the agent worked). And where the prompt hook
    /// could not reach the daemon, an earlier prompt's time is used, which
    /// keeps less, never more.
    pub fn set_session_mode_by_agent(
        &mut self,
        session: &str,
        choice: Choice,
    ) -> rusqlite::Result<SessionMode> {
        let now = now_ms();
        let before = self.mode_of(&Who {
            session: Some(session.to_string()),
            hint: None,
            among: Vec::new(),
        })?;
        let keeps_less = before.record
            && (choice == Choice::Off || (choice == Choice::Personal && before.mode == Mode::Work));
        let at = match keeps_less {
            true => self
                .meta_get(&format!("{LAST_PROMPT}{session}"))?
                .and_then(|v| v.parse::<i64>().ok())
                .map_or(now, |p| (p - PROMPT_SLACK_MS).min(now)),
            false => now,
        };
        self.switch_mode(session, choice, at)
    }

    /// The prompt hook saw a message from the user in `session`, now: where
    /// a switch to off by the agent's tool is logged from.
    pub fn note_prompt(&self, session: &str) -> rusqlite::Result<()> {
        self.meta_set(&format!("{LAST_PROMPT}{session}"), &now_ms().to_string())
    }

    fn switch_mode(
        &mut self,
        session: &str,
        choice: Choice,
        at: i64,
    ) -> rusqlite::Result<SessionMode> {
        let before = self.mode_of(&Who {
            session: Some(session.to_string()),
            hint: None,
            among: Vec::new(),
        })?;
        let after = before.after(choice);
        let log_key = format!("{MODE_LOG}{session}");
        // The first switch also writes down what came before it, from the
        // start of time, so the stretch before it reads as it was then: a
        // fork's, its parent's log, which its copied history was said under.
        // Never before the last switch logged, so the log stays in order.
        let log = match after != before {
            true => {
                let had = self.mode_log(session)?;
                let had = had.unwrap_or_else(|| format!("0 {}", before.stored()));
                let last = had
                    .lines()
                    .filter_map(|l| l.split_once(' ')?.0.parse::<i64>().ok())
                    .max()
                    .unwrap_or(0);
                let logged = at.max(last);
                Some((format!("{had}\n{logged} {}", after.stored()), logged))
            }
            false => None,
        };
        let tx = self.conn.transaction()?;
        let set = "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value";
        tx.execute(
            set,
            [
                format!("{SESSION_MODE}{session}"),
                after.stored().to_string(),
            ],
        )?;
        if let Some((log, logged)) = log {
            tx.execute(set, [log_key, log])?;
            // What the re-telling watch kept from the stretch now logged as
            // keeping nothing goes with the switch, however late it landed:
            // a switch by the agent is logged from before its own call.
            if before.record && !after.record {
                forget_unrecorded(&tx, session, logged.div_euclid(1000))?;
            }
            crate::archive::reread(&tx, session, logged.div_euclid(1000))?;
        }
        tx.execute(
            "INSERT OR IGNORE INTO meta (key, value) VALUES (?1, ?2)",
            [MODES_USED.to_string(), now().to_string()],
        )?;
        tx.commit()?;
        Ok(after)
    }

    /// `session`'s mode log as stored: its own, else, for a fork that never
    /// chose a mode of its own, its parent's, since until it chooses it is
    /// in whatever mode its parent is (`mode_of`), and its copied history
    /// was said in the parent. One level, as `mode_of` follows one.
    fn mode_log(&self, session: &str) -> rusqlite::Result<Option<String>> {
        if let Some(own) = self.meta_get(&format!("{MODE_LOG}{session}"))? {
            return Ok(Some(own));
        }
        if self
            .meta_get(&format!("{SESSION_MODE}{session}"))?
            .is_some()
        {
            return Ok(None);
        }
        match self.meta_get(&format!("{}{session}", crate::watcher::FORKED_FROM))? {
            Some(parent) => self.meta_get(&format!("{MODE_LOG}{parent}")),
            None => Ok(None),
        }
    }

    /// Which modes `session` was in when (`ModeHistory`).
    pub fn mode_history(&self, session: &str) -> rusqlite::Result<ModeHistory> {
        Ok(match self.mode_log(session)? {
            Some(log) => ModeHistory::Log(
                log.lines()
                    .filter_map(|l| {
                        let (at, mode) = l.split_once(' ')?;
                        Some((at.parse::<i64>().ok()?, SessionMode::from_stored(mode)?))
                    })
                    .collect(),
            ),
            None => ModeHistory::Steady(self.mode_of(&Who {
                session: Some(session.to_string()),
                hint: None,
                among: Vec::new(),
            })?),
        })
    }

    /// Is it known which mode everything in `session` was said in? Not for
    /// one switched before switches were dated: what it was then in is all
    /// that is left of them.
    pub fn modes_dated(&self, session: &str) -> rusqlite::Result<bool> {
        if let ModeHistory::Log(log) = self.mode_history(session)? {
            return Ok(log.first().is_none_or(|(_, m)| *m == SessionMode::DEFAULT));
        }
        let chosen = |s: &str| self.meta_get(&format!("{SESSION_MODE}{s}"));
        let parent = self.meta_get(&format!("{}{session}", crate::watcher::FORKED_FROM))?;
        Ok(chosen(session)?.is_none()
            && parent.map(|p| chosen(&p)).transpose()?.flatten().is_none())
    }

    /// The mode `session` was in at `unix_ms`: the last switch at or before
    /// then. A session never switched since the log began is in the mode
    /// `mode_of` gives it, as before.
    pub fn mode_at(&self, session: &str, unix_ms: i64) -> rusqlite::Result<SessionMode> {
        Ok(self.mode_history(session)?.at(unix_ms))
    }

    /// Every mode `session` was in from `from_ms` to `to_ms`
    /// (`ModeHistory::between`).
    pub fn modes_between(
        &self,
        session: &str,
        from_ms: i64,
        to_ms: i64,
    ) -> rusqlite::Result<Vec<SessionMode>> {
        Ok(self.mode_history(session)?.between(from_ms, to_ms))
    }

    /// Move one current memory to personal or work, whatever stretch it was
    /// said in: a person's call, from the dashboard or `delias move`, and
    /// never an agent's. History stays where it was said, as with `move_to`,
    /// and so do the user's pins, which are theirs in every mode. A link to
    /// a global memory hides it only while both carry one label (see
    /// `View::select`), so it is kept: moved back, it is the same judgment of
    /// the same two texts. Moved out of work, it gives work sessions back
    /// the work memory it replaced, which they would otherwise lose to a
    /// replacement they cannot see; moved into work it gives nothing back,
    /// since a personal session sees work memories. Made personal, it is
    /// shown to no other scope any more (`share`), nor is the version it
    /// gives back. False when there is no such current memory.
    ///
    /// Known limit: moved back into work, it does not replace again what it
    /// gave back; both stay current until reconcile or a person settles it.
    /// Known limit: moved into work, it is not reconciled against a work
    /// memory on the same subject either; both stay current.
    /// Known limit: moved out of work, the work memory it gives back is seen
    /// by personal sessions too, which see work memories, so they are shown
    /// the old value beside the new one.
    pub fn set_label(&mut self, id: &str, mode: Mode) -> rusqlite::Result<bool> {
        let work = self.work_label()?;
        let label = match mode {
            Mode::Work => Some(work.clone()),
            Mode::Personal => self.default_scope()?,
        };
        let tx = self.conn.transaction()?;
        let had: Option<Option<String>> = tx
            .query_row(
                "SELECT scope FROM memories WHERE id=?1 AND status='active' \
                 AND agent NOT IN (?2, ?3)",
                params![id, RETOLD, RETOLD_CANDIDATE],
                |r| r.get(0),
            )
            .optional()?;
        let Some(had) = had else {
            return Ok(false);
        };
        tx.execute(
            "UPDATE memories SET scope=?2 WHERE id=?1",
            params![id, label],
        )?;
        if mode == Mode::Personal {
            for r in chain_rows(&tx, id)? {
                tx.execute("DELETE FROM memory_audience WHERE memory_id=?1", [r.id])?;
            }
        }
        if had.as_deref() == Some(&work) && label.as_deref() != Some(&work) {
            let replaced: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT p.id FROM memories p JOIN memories s ON p.superseded_by = s.id \
                     WHERE s.id=?1 AND p.status='superseded' AND p.rowid < s.rowid \
                     AND p.scope IS ?2",
                )?;
                stmt.query_map(params![id, work], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?
            };
            for earlier in &replaced {
                bring_back(&tx, earlier)?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    /// The scope of a memory written without naming one, which is every
    /// memory written today.
    pub fn default_scope(&self) -> rusqlite::Result<Option<String>> {
        self.scope_of(&NewMemory::new(String::new()))
    }

    /// Make this one person's store in a team: everything written from now
    /// on, and everything here without a label, is `person:<name>`; rows
    /// imported with another label keep it. Every status,
    /// so a chain of versions stays in one scope; an earlier name's rows
    /// follow to the new one, and the same name again changes nothing. One
    /// transaction, so reconcile never sees half a store relabelled and
    /// files a duplicate beside a row it could no longer see. Returns how
    /// many rows were relabelled. `name` must already have passed
    /// `Scope::parse` as `person:<name>`.
    ///
    /// A name that already labels rows here, which only an import can have
    /// put there, makes them this store's own: restoring one's own export
    /// needs exactly that, whichever of the two comes first.
    ///
    /// Known limit: there is no way back to an unlabelled store.
    pub fn set_person(&mut self, name: &str) -> rusqlite::Result<usize> {
        let label = format!("person:{name}");
        let tx = self.conn.transaction()?;
        let before: Option<String> = tx
            .query_row("SELECT value FROM meta WHERE key = ?1", [PERSON], |r| {
                r.get(0)
            })
            .optional()?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [PERSON, name],
        )?;
        let mut n = tx.execute(
            "UPDATE memories SET scope = ?1 WHERE scope IS NULL",
            [&label],
        )?;
        // Work memories follow the name too: `work:me` from before any name,
        // and the earlier name's.
        let work = format!("work:{name}");
        n += tx.execute(
            "UPDATE memories SET scope = ?1 WHERE scope = 'work:me' AND ?1 != 'work:me'",
            [&work],
        )?;
        let before = before.filter(|b| b != name);
        if let Some(before) = &before {
            n += tx.execute(
                "UPDATE memories SET scope = ?1 WHERE scope = ?2",
                [&label, &format!("person:{before}")],
            )?;
            n += tx.execute(
                "UPDATE memories SET scope = ?1 WHERE scope = ?2",
                [&work, &format!("work:{before}")],
            )?;
        }
        // The conversations, too. Uncounted: the answer is about memories.
        crate::archive::rename_scope(&tx, None, &label)?;
        crate::archive::rename_scope(&tx, Some("work:me"), &work)?;
        if let Some(before) = &before {
            crate::archive::rename_scope(&tx, Some(&format!("person:{before}")), &label)?;
            crate::archive::rename_scope(&tx, Some(&format!("work:{before}")), &work)?;
        }
        // Who memories were shared with, and by whom, follow the same names.
        // `OR REPLACE`: one may be shared with the new name already.
        let shown = "UPDATE OR REPLACE memory_audience SET scope = ?1 WHERE scope = ?2";
        let by = "UPDATE memory_audience SET granted_by = ?1 WHERE granted_by = ?2";
        tx.execute(shown, [&work, "work:me"])?;
        tx.execute(by, [&label, "person:me"])?;
        if let Some(before) = &before {
            tx.execute(shown, [&label, &format!("person:{before}")])?;
            tx.execute(shown, [&work, &format!("work:{before}")])?;
            tx.execute(by, [&label, &format!("person:{before}")])?;
        }
        tx.commit()?;
        Ok(n)
    }
}

const SAVED_IN_SQL: &str =
    "SELECT count(*) FROM memories WHERE session_id = ?1 AND status = 'active'";

/// Give back what `id`, a memory of `session`, replaced from elsewhere:
/// walking back through the session's own drafts, since a session that
/// changed its mind twice holds the other's fact two links down. Only a
/// memory that was current and then replaced comes back (`rowid` below its
/// successor's): one filed straight into history as an older statement was
/// inserted after what it sits under, and never was current. Returns how
/// many came back.
fn restore_replaced(tx: &Connection, id: &str, session: &str) -> rusqlite::Result<usize> {
    let mut restored = 0;
    let mut todo = vec![id.to_string()];
    while let Some(next) = todo.pop() {
        let replaced: Vec<(String, Option<String>)> = {
            let mut stmt = tx.prepare(
                "SELECT p.id, p.session_id FROM memories p JOIN memories s \
                 ON p.superseded_by = s.id \
                 WHERE s.id=?1 AND p.status='superseded' AND p.rowid < s.rowid",
            )?;
            stmt.query_map([&next], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for (earlier, from) in replaced {
            if from.as_deref() == Some(session) {
                todo.push(earlier);
                continue;
            }
            bring_back(tx, &earlier)?;
            restored += 1;
        }
    }
    Ok(restored)
}

/// Drop what `crate::retell` kept from `session` said at or after `second`
/// (whole seconds, so the switch's own second counts as keeping nothing):
/// its sentences with their vectors, and every pin or candidate written
/// from one of them, gone rather than forgotten, since the user never meant
/// the text kept. What such a pin replaced is current again when the pin
/// was; otherwise it points at whatever replaced the pin.
fn forget_unrecorded(tx: &Connection, session: &str, second: i64) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM user_sentences WHERE session=?1 AND said_at >= ?2",
        params![session, second],
    )?;
    let pins: Vec<(String, i64, Option<String>, bool)> = {
        let mut stmt = tx.prepare(
            "SELECT id, rowid, superseded_by, status = 'active' FROM memories \
             WHERE session_id=?1 AND said_at >= ?2 AND agent IN (?3, ?4)",
        )?;
        stmt.query_map(params![session, second, RETOLD, RETOLD_CANDIDATE], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    let gone = |id: &str| pins.iter().find(|p| p.0 == id);
    for (id, rowid, next, active) in &pins {
        // What replaced this pin, past the others going with it, and whether
        // the last of those was the one shown.
        let (mut next, mut shown) = (next.clone(), *active);
        while let Some((_, _, after, on)) = next.as_deref().and_then(gone) {
            (next, shown) = (after.clone(), *on);
        }
        let replaced: Vec<(String, i64, bool)> = {
            let mut stmt = tx.prepare(
                "SELECT id, rowid, status = 'superseded' FROM memories WHERE superseded_by=?1",
            )?;
            stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for (old, old_rowid, superseded) in replaced {
            if gone(&old).is_some() {
                continue;
            }
            if next.is_none() && shown && superseded && old_rowid < *rowid {
                bring_back(tx, &old)?;
            } else {
                tx.execute(
                    "UPDATE memories SET superseded_by=?1 WHERE id=?2",
                    params![next, old],
                )?;
            }
        }
    }
    for (id, ..) in &pins {
        if let Some(row) = indexed_row(tx, id)? {
            row.unindex(tx)?;
        }
        // Links among them first, so the deletes cannot trip the FK.
        tx.execute("UPDATE memories SET superseded_by=NULL WHERE id=?1", [id])?;
        tx.execute("DELETE FROM meta WHERE key = ?1", [rewords_key(id)])?;
    }
    for (id, ..) in &pins {
        tx.execute("DELETE FROM memories WHERE id=?1", [id])?;
    }
    Ok(())
}

/// Which modes a session was in when (`Store::mode_history`).
#[derive(Debug, Clone)]
pub enum ModeHistory {
    /// Never switched since the log began: one mode throughout.
    Steady(SessionMode),
    /// `(unix ms, mode)` per switch, oldest first, the first the mode before
    /// the first switch (`MODE_LOG`).
    Log(Vec<(i64, SessionMode)>),
}

impl ModeHistory {
    /// Every mode from `from_ms` to `to_ms`, oldest first: the one at
    /// `from_ms`, then each switched to by `to_ms`. Never empty, and no two
    /// neighbours alike, since only a change is logged: one entry means one
    /// mode throughout.
    pub fn between(&self, from_ms: i64, to_ms: i64) -> Vec<SessionMode> {
        let log = match self {
            Self::Steady(m) => return vec![*m],
            Self::Log(log) => log,
        };
        let at_start = log
            .iter()
            .take_while(|(at, _)| *at <= from_ms)
            .last()
            .map_or(SessionMode::DEFAULT, |(_, m)| *m);
        std::iter::once(at_start)
            .chain(
                log.iter()
                    .filter(|(at, _)| *at > from_ms && *at <= to_ms)
                    .map(|(_, m)| *m),
            )
            .collect()
    }

    /// The mode at `unix_ms`: the last switch at or before then.
    pub fn at(&self, unix_ms: i64) -> SessionMode {
        self.between(unix_ms, unix_ms)[0]
    }
}
