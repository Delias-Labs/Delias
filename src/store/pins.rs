//! What the user typed, and the rules they told twice: kept, compared and pinned
//! (see `crate::retell`).

use super::search::{decode_vector, dot_bytes, encode_vector};
use super::sessions::DISCARDED;
use super::{
    COLS, Memory, NewMemory, RETOLD, RETOLD_CANDIDATE, Store, View, insert_tx, never_pushed_sql,
    supersede_rows,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};

impl Store {
    /// The shown pins a waiting re-telling `id` re-words: those within
    /// `SAME_PIN` of its own wording, and those `observe` found beside it
    /// through the earlier sentence it repeats (a reversal can sit just under
    /// the threshold of the pin it reverses), or what has since replaced them.
    /// Empty unless it is a current candidate with a project; only active pins
    /// of that project count.
    pub(super) fn pins_reworded_by(&self, id: &str) -> rusqlite::Result<Vec<String>> {
        let row = self
            .conn
            .query_row(
                "SELECT project, embedding, scope FROM memories \
                 WHERE id=?1 AND agent=?2 AND status='active'",
                params![id, RETOLD_CANDIDATE],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<Vec<u8>>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((Some(project), blob, scope)) = row else {
            return Ok(Vec::new());
        };
        let mut out: Vec<String> = match blob {
            Some(blob) => self
                .pins_near(
                    &View::exactly(Some(project.clone())).within(scope),
                    &decode_vector(&blob),
                    crate::retell::SAME_PIN,
                    "active",
                )?
                .into_iter()
                .filter(|(pin, agent)| agent == RETOLD && pin != id)
                .map(|(pin, _)| pin)
                .collect(),
            None => Vec::new(),
        };
        let record = self.meta_get(&rewords_key(id))?.unwrap_or_default();
        let named: Vec<String> = record
            .split(',')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect();
        for pin in current_pins(&self.conn, &project, &named, id)? {
            if !out.contains(&pin) {
                out.push(pin);
            }
        }
        Ok(out)
    }

    /// Keep one sentence the user typed. False when it was already kept —
    /// the same words in the same session in the same second are a
    /// transcript read twice, not the user saying it again.
    pub fn add_sentence(
        &self,
        project: &str,
        session: &str,
        said_at: i64,
        text: &str,
        vector: &[f32],
        source_ref: Option<&str>,
    ) -> rusqlite::Result<bool> {
        Ok(self.conn.execute(
            "INSERT OR IGNORE INTO user_sentences \
             (project, session, said_at, text, vector, source_ref) VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                project,
                session,
                said_at,
                text,
                encode_vector(vector),
                source_ref
            ],
        )? > 0)
    }

    /// Is this sentence already kept? See `add_sentence`.
    pub fn has_sentence(&self, session: &str, said_at: i64, text: &str) -> rusqlite::Result<bool> {
        self.conn
            .query_row(
                "SELECT 1 FROM user_sentences WHERE session=?1 AND said_at=?2 AND text=?3",
                params![session, said_at, text],
                |_| Ok(()),
            )
            .optional()
            .map(|r| r.is_some())
    }

    /// The sentence of this project closest in meaning to `vector`, if one
    /// reaches `floor`, among those said strictly before `said_at` in another
    /// session or at least `apart` seconds before it. The earliest wins a tie.
    /// Never one said while its session kept nothing, which a switch to off
    /// drops (`forget_unrecorded`) and is asked about here as well.
    pub fn said_before(
        &self,
        project: &str,
        session: &str,
        said_at: i64,
        vector: &[f32],
        floor: f32,
        apart: i64,
    ) -> rusqlite::Result<Option<Earlier>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT text, source_ref, vector, session, said_at FROM user_sentences \
             WHERE project=?1 AND said_at < ?3 AND (session != ?2 OR said_at <= ?3 - ?4) \
             ORDER BY said_at, id",
        )?;
        let mut rows = stmt.query(params![project, session, said_at, apart])?;
        let mut best: Option<Earlier> = None;
        while let Some(row) = rows.next()? {
            let blob = row.get_ref(2)?.as_blob()?;
            let score = dot_bytes(vector, blob);
            let kept = |from: String, at: i64| -> rusqlite::Result<bool> {
                let ms = at * 1000;
                Ok(self
                    .modes_between(&from, ms, ms + 999)?
                    .iter()
                    .all(|m| m.record))
            };
            if score >= floor
                && best.as_ref().is_none_or(|b| score > b.score)
                && kept(row.get(3)?, row.get(4)?)?
            {
                best = Some(Earlier {
                    text: row.get(0)?,
                    source_ref: row.get(1)?,
                    vector: decode_vector(blob),
                    score,
                });
            }
        }
        Ok(best)
    }

    /// The pins and candidates `view` sees with this `status` whose wording
    /// is at least `floor` close to `vector`: (id, agent).
    ///
    /// Not one forgotten by `forget_session`: a dropped branch takes back
    /// what it said, which is not the user deciding a rule should go.
    pub fn pins_near(
        &self,
        view: &View,
        vector: &[f32],
        floor: f32,
        status: &str,
    ) -> rusqlite::Result<Vec<(String, String)>> {
        let (sql, args) = view.select(
            "id, agent, embedding",
            "status=? AND agent IN (?, ?) AND embedding IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM meta WHERE key = ? || memories.session_id)",
            &[
                Value::Text(status.into()),
                Value::Text(RETOLD.into()),
                Value::Text(RETOLD_CANDIDATE.into()),
                Value::Text(DISCARDED.into()),
            ],
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(args.iter()))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            if dot_bytes(vector, row.get_ref(2)?.as_blob()?) >= floor {
                out.push((row.get(0)?, row.get(1)?));
            }
        }
        Ok(out)
    }

    /// Store a pin with its vector, replacing the pins it repeats: they
    /// become its history, as a superseded memory does.
    ///
    /// A candidate also keeps `rewords`, the shown pins it re-words but may
    /// not replace until approved (`release`), plus those of the candidates
    /// it replaces: a reversal said a third time still re-words the pin the
    /// second one did, though it may sit too far from that pin to find it.
    /// A pin replaces those too, as approving the candidates it replaces
    /// would have.
    ///
    /// A replaced candidate keeps its own record: discarding the session
    /// that replaced it (`forget_session`) makes it current again, and it
    /// must still re-word what it did.
    pub fn pin(
        &mut self,
        new: NewMemory,
        vector: &[f32],
        replaces: &[String],
        rewords: &[String],
    ) -> rusqlite::Result<Memory> {
        let candidate = new.agent == RETOLD_CANDIDATE;
        let tx = self.conn.transaction()?;
        let m = insert_tx(&tx, new)?;
        tx.execute(
            "UPDATE memories SET embedding = ?2, embedded = 1 WHERE id = ?1",
            params![m.id, encode_vector(vector)],
        )?;
        supersede_rows(&tx, &m.id, replaces)?;
        let mut kept: Vec<String> = rewords.to_vec();
        for old in replaces {
            let key = rewords_key(old);
            let had: Option<String> = tx
                .query_row("SELECT value FROM meta WHERE key = ?1", [&key], |r| {
                    r.get(0)
                })
                .optional()?;
            for pin in had.iter().flat_map(|v| v.split(',')) {
                if !kept.iter().any(|k| k == pin) {
                    kept.push(pin.to_string());
                }
            }
        }
        kept.retain(|k| !replaces.contains(k));
        if candidate {
            if !kept.is_empty() {
                tx.execute(
                    "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
                    params![rewords_key(&m.id), kept.join(",")],
                )?;
            }
        } else if let Some(project) = &m.project {
            let pins = current_pins(&tx, project, &kept, &m.id)?;
            supersede_rows(&tx, &m.id, &pins)?;
        }
        tx.commit()?;
        Ok(m)
    }

    /// What a model about to read more of `session` is shown as already
    /// stored, newest first: what it left in `scope` before, and the pinned
    /// rules that hold in `project`. Nothing that is held back from sessions:
    /// a model that leaves out what it is shown would leave out the user
    /// saying it themselves, and the held one never reaches anybody.
    pub fn already_stored(
        &self,
        session: Option<&str>,
        scope: Option<&str>,
        project: Option<&str>,
    ) -> rusqlite::Result<Vec<Memory>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLS} FROM memories WHERE session_id = ?1 AND status = 'active' \
               AND scope IS ?2 AND agent NOT IN ({}, '{RETOLD}') ORDER BY rowid DESC",
            never_pushed_sql()
        ))?;
        let mut stored: Vec<Memory> = stmt
            .query_map(params![session, scope], Memory::from_row)?
            .collect::<rusqlite::Result<_>>()?;
        let pins = self.rules(&match project {
            Some(p) => View::in_project(p),
            None => View::exactly(None),
        })?;
        stored.splice(0..0, pins.into_iter().filter(|p| p.agent == RETOLD));
        Ok(stored)
    }

    /// Current pins and candidates `view` sees, newest re-telling first.
    pub fn rules(&self, view: &View) -> rusqlite::Result<Vec<Memory>> {
        // `seq` because an ORDER BY over a UNION can name only what it returns.
        let (mut sql, args) = view.select(
            &format!("{COLS}, rowid AS seq"),
            "status='active' AND agent IN (?, ?)",
            &[
                Value::Text(RETOLD.into()),
                Value::Text(RETOLD_CANDIDATE.into()),
            ],
        );
        sql.push_str(" ORDER BY said_at DESC, seq DESC");
        let mut stmt = self.conn.prepare(&sql)?;
        stmt.query_map(params_from_iter(args.iter()), Memory::from_row)?
            .collect()
    }
}

/// An earlier sentence a new one repeats: see `Store::said_before`.
#[derive(Debug, Clone)]
pub struct Earlier {
    pub text: String,
    pub source_ref: Option<String>,
    pub vector: Vec<f32>,
    pub score: f32,
}

/// Meta key holding the pins a waiting re-telling re-words: see `Store::pin`.
pub(super) fn rewords_key(candidate: &str) -> String {
    format!("retold_near:{candidate}")
}

/// The shown pins of `project` that the pins `named` in a re-telling's
/// record are now, `not` aside: each followed along what superseded it, since
/// the pin a waiting re-telling re-words may since have been replaced by a
/// newer wording, said with a key or approved. By project and not by `View`:
/// both callers hand the result to `supersede_rows`, which leaves alone
/// every row outside the scope of the pin that replaces them.
fn current_pins(
    conn: &Connection,
    project: &str,
    named: &[String],
    not: &str,
) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "WITH RECURSIVE head(id, n) AS (SELECT ?1, 0 UNION ALL \
           SELECT m.superseded_by, head.n + 1 FROM memories m JOIN head ON m.id = head.id \
           WHERE m.status = 'superseded' AND m.superseded_by IS NOT NULL AND head.n < 64) \
         SELECT m.id FROM head JOIN memories m ON m.id = head.id \
         WHERE m.status = 'active' AND m.agent = ?2 AND m.project = ?3",
    )?;
    let mut out = Vec::new();
    for id in named {
        for pin in stmt.query_map(params![id, RETOLD, project], |r| r.get::<_, String>(0))? {
            let pin = pin?;
            if pin != not && !out.contains(&pin) {
                out.push(pin);
            }
        }
    }
    Ok(out)
}
