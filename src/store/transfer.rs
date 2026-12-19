//! Export and import.

use super::places::moves;
use super::search::fts_add;
use super::{COLS, Memory, NewMemory, Store, get_tx, insert_row, scope_of};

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
            let row = Memory {
                content: crate::secrets::scrub(&m.content).into_owned(),
                subject: m
                    .subject
                    .as_deref()
                    .map(|s| crate::secrets::scrub(s).into_owned()),
                project: m.project.as_deref().map(|p| moves.follow(p)),
                embedded: 0, // re-embedded here, by this store's own model
                said_at: m.said_at.or(Some(m.created_at)),
                scope: m.scope.clone().or_else(|| default.clone()),
                ..m.clone()
            };
            insert_row(&tx, &row)?;
            if m.status == "active" {
                fts_add(
                    &tx,
                    tx.last_insert_rowid(),
                    &row.content,
                    row.subject.as_deref(),
                )?;
            }
            added += 1;
        }
        tx.commit()?;
        Ok(added)
    }
}
