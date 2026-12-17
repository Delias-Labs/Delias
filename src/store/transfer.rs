//! Export and import.

use super::places::moves;
use super::search::fts_add;
use super::{COLS, Memory, NewMemory, Store, get_tx, scope_of};
use rusqlite::params;

impl Store {
    /// Every row, every status, oldest first. Vectors are not included: they
    /// belong to one embedding model, and the importing side re-embeds.
    /// Known limit: nor is who a memory is shared with (`share`), so in a
    /// restored store each is shown only to its own scope again.
    pub fn export_all(&self) -> rusqlite::Result<Vec<Memory>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {COLS} FROM memories ORDER BY created_at, id"
        ))?;
        let rows = st.query_map([], Memory::from_row)?;
        rows.collect()
    }

    /// Bring rows in as they were — ids, versions, status, supersede links —
    /// skipping any id already here, so importing twice changes nothing.
    /// Returns how many were added.
    ///
    /// Goes through the same choke point as every other write: a row lands in
    /// the search index exactly when it is active, and never otherwise.
    pub fn import(&mut self, rows: &[Memory]) -> rusqlite::Result<usize> {
        let tx = self.conn.transaction()?;
        // A supersede link points at a *later* row; whichever order the file
        // is in, some link is checked before its target exists.
        tx.execute_batch("PRAGMA defer_foreign_keys = ON")?;
        // An unlabelled row joins this store's own scope: in a team install,
        // its person's.
        let default = scope_of(&tx, &NewMemory::new(String::new()))?;
        let moves = moves(&tx)?;
        let mut added = 0;
        for m in rows {
            if get_tx(&tx, &m.id)?.is_some() {
                continue;
            }
            // A file exported before credentials were redacted, or written
            // by hand, still lands without them.
            let content = crate::secrets::scrub(&m.content);
            let subject = m.subject.as_deref().map(crate::secrets::scrub);
            tx.execute(
                &format!(
                    "INSERT INTO memories ({COLS}) VALUES \
                     (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)"
                ),
                params![
                    m.id,
                    m.kind,
                    content.as_ref(),
                    subject.as_deref(),
                    m.project.as_deref().map(|p| moves.follow(p)),
                    m.agent,
                    m.session_id,
                    m.source,
                    m.source_ref,
                    m.confidence,
                    m.status,
                    m.superseded_by,
                    m.version,
                    m.event_at,
                    m.created_at,
                    m.updated_at,
                    0, // re-embedded here, by this store's own model
                    m.corroborations,
                    m.said_at.or(Some(m.created_at)),
                    m.scope.as_ref().or(default.as_ref())
                ],
            )?;
            if m.status == "active" {
                fts_add(&tx, tx.last_insert_rowid(), &content, subject.as_deref())?;
            }
            added += 1;
        }
        tx.commit()?;
        Ok(added)
    }
}
