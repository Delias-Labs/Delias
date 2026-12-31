//! Where a project folder is now: what `project::Moves` knows, kept in meta, and
//! taking what is stored under a folder along when it moves.

use super::Store;
use crate::project::{Asked, Moves};
use rusqlite::Connection;
use std::path::Path;

impl Store {
    /// Every folder known to have moved (`relocate`).
    pub fn moves(&self) -> rusqlite::Result<Moves> {
        moves(&self.conn)
    }

    /// `project` where its folder is now: see `Moves::follow`. Asked under the
    /// lock the answer is used under, since a folder can move while a model is
    /// answering.
    pub fn follow(&self, project: Option<String>) -> rusqlite::Result<Option<String>> {
        follow(&self.conn, project)
    }

    /// The project to read for `asked`: its name as given, but for a link with
    /// nothing stored under it, where a save through the link goes. So no
    /// question that found something finds less.
    ///
    /// Known limit: while anything, a forgotten memory too, is stored under the
    /// link's own name, what is saved through it is read by the folder's name
    /// only. `relocate` brings the two together.
    pub fn to_read(&self, asked: Option<Asked>) -> rusqlite::Result<Option<String>> {
        let Some(Asked { given, leads_to }) = asked else {
            return Ok(None);
        };
        let moves = self.moves()?;
        let at = moves.follow(&given);
        let Some(saved) = leads_to else {
            return Ok(Some(at));
        };
        let holds: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM memories WHERE project = ?1) \
             OR EXISTS(SELECT 1 FROM passages WHERE project = ?1)",
            [&at],
            |r| r.get(0),
        )?;
        Ok(Some(if holds { at } else { moves.follow(&saved) }))
    }

    /// A session starts in `project`: that is where its folder is now, and no
    /// other. When it was last seen under another path, and no folder stands
    /// there now, what is stored there comes along.
    pub fn arrived(&self, project: &str) -> rusqlite::Result<()> {
        if !Path::new(project).is_absolute() || !crate::project::is_dir(project) {
            return Ok(());
        }
        let here = crate::project::resolve_str(project);
        // A linked worktree whose repository moved names where that was.
        if !crate::project::is_dir(&here) {
            return Ok(());
        }
        let folder = crate::project::identity(&here);
        let before = self.moves()?;
        let was = folder.as_ref().and_then(|f| before.known.get(f));
        if let Some(was) = was.filter(|was| **was != here && !crate::project::stands(was)) {
            let (notes, passages) = self.relocate(was, &here)?;
            tracing::info!(
                "{was} is {here} now: {notes} notes and {passages} passages moved with it"
            );
            return Ok(());
        }
        let mut now = before.clone();
        now.seen(folder, &here);
        if now != before {
            let tx = self.conn.unchecked_transaction()?;
            save_moves(&tx, &now)?;
            tx.commit()?;
        }
        Ok(())
    }

    /// `project` has memory, stands where it is stored, and no session has
    /// shown it yet: one from before Delias told folders apart, or that only
    /// tools saved to. Known from here on, a later move of it is seen. What a
    /// session did show is left as it is.
    pub fn first_seen(&self, project: &str) -> rusqlite::Result<()> {
        let Some(folder) = crate::project::identity(project) else {
            return Ok(());
        };
        let mut moves = self.moves()?;
        if moves.known.contains_key(&folder) || moves.known.values().any(|at| at == project) {
            return Ok(());
        }
        moves.seen(Some(folder), project);
        let tx = self.conn.unchecked_transaction()?;
        save_moves(&tx, &moves)?;
        tx.commit()
    }

    /// The folder `from` is at `to` now: everything stored under it, or under
    /// a folder inside it, belongs to `to`, and so does what names it later
    /// (`moves`). Every version and every status, and nothing but the project
    /// changes: not when a memory was updated, its labels, or who it is shared
    /// with. Returns how many current notes and how many passages moved.
    ///
    /// Known limit: what both places already held twice stays twice.
    /// And a line not read yet goes by the folder it names: to a project made
    /// at the old path, if one is there before the line is read.
    pub fn relocate(&self, from: &str, to: &str) -> rusqlite::Result<(usize, usize)> {
        if from == to {
            return Ok((0, 0));
        }
        let tx = self.conn.unchecked_transaction()?;
        let mut moves = self.moves()?;
        moves.went(from, to);
        // A folder inside a repository is where its things went, not a project.
        if crate::project::resolve_str(to) == to {
            moves.seen(crate::project::identity(to), to);
        }
        save_moves(&tx, &moves)?;
        // Under any of its names, not only the last: a session open since
        // before saves by the old one, and the folder may have been back there.
        let there = |old: &str| {
            let new = match crate::project::below(from, old) {
                Some(rest) => format!("{to}{rest}"),
                None => moves.follow(old),
            };
            // A project inside goes by its name alone, and waits there for a
            // session to show where it is.
            let new = match moves.known.values().any(|at| *at == new) {
                true => new,
                false => moves.project_at(&new),
            };
            (new != old).then_some(new)
        };

        let mut passages = 0;
        let mut notes = 0;
        for table in ["memories", "passages", "user_sentences"] {
            for old in projects_in(&tx, table)? {
                let Some(new) = there(&old) else { continue };
                if table == "memories" {
                    notes += tx.query_row(
                        "SELECT COUNT(*) FROM memories WHERE project = ?1 AND status = 'active'",
                        [&old],
                        |r| r.get::<_, i64>(0),
                    )? as usize;
                }
                let moved = tx.execute(
                    &format!("UPDATE {table} SET project = ?2 WHERE project = ?1"),
                    [&old, &new],
                )?;
                if table == "passages" {
                    passages += moved;
                }
            }
        }
        // What was said there and waits to be read: by then another project
        // may stand at the old path, and that name would be its own.
        let waiting: Vec<String> = tx
            .prepare(
                "SELECT DISTINCT payload ->> 'project' FROM jobs \
                 WHERE status <> 'done' AND payload ->> 'project' IS NOT NULL ORDER BY 1",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for old in waiting {
            let Some(new) = there(&old) else { continue };
            tx.execute(
                "UPDATE jobs SET payload = json_set(payload, '$.project', ?2) \
                 WHERE status <> 'done' AND payload ->> 'project' = ?1",
                [&old, &new],
            )?;
        }

        let ask = crate::watcher::AGENT_ASK;
        for key in self.meta_keys(ask)? {
            // The others are of sessions (`record_agent_ask`).
            let project = Some(&key[ask.len()..]).filter(|p| Path::new(p).is_absolute());
            let Some(new) = project.and_then(there) else {
                continue;
            };
            // What was asked in the new place already is the later of the two.
            tx.execute(
                "UPDATE OR IGNORE meta SET key = ?2 WHERE key = ?1",
                [&key, &format!("{ask}{new}")],
            )?;
            self.meta_delete(&key)?;
        }
        tx.commit()?;
        Ok((notes, passages))
    }

    /// Is anything stored under `folder`, or under a folder inside it?
    pub fn holds_project(&self, folder: &str) -> rusqlite::Result<bool> {
        for table in ["memories", "passages", "user_sentences"] {
            let mut stored = projects_in(&self.conn, table)?.into_iter();
            if stored.any(|p| crate::project::below(folder, &p).is_some()) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Every project, the fullest first, with how many current notes and how
    /// many passages it holds.
    pub fn project_sizes(&self) -> rusqlite::Result<Vec<(String, i64, i64)>> {
        let mut q = self.conn.prepare(
            "SELECT project, SUM(notes), SUM(passages) FROM ( \
               SELECT project, COUNT(*) AS notes, 0 AS passages FROM memories \
                 WHERE status = 'active' AND project IS NOT NULL GROUP BY project \
               UNION ALL \
               SELECT project, 0, COUNT(*) FROM passages \
                 WHERE project IS NOT NULL GROUP BY project) \
             GROUP BY project ORDER BY SUM(notes) + SUM(passages) DESC, project",
        )?;
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect()
    }
}

/// Meta key naming where a folder that moved is now, `project_moved:<old path>`.
const PROJECT_MOVED: &str = "project_moved:";

/// Meta key naming where a folder was last seen, `project_at:<identity>`
/// (`project::identity`).
pub(super) const PROJECT_AT: &str = "project_at:";

/// Both kinds of row: no other key comes between them.
const MOVES: &str = "key >= 'project_at:' AND key < 'project_moved;'";

pub(super) fn moves(conn: &Connection) -> rusqlite::Result<Moves> {
    // A range, not a prefix test: this is asked on every read and write, and
    // meta holds a few rows for every session there ever was.
    let mut q = conn.prepare_cached(&format!("SELECT key, value FROM meta WHERE {MOVES}"))?;
    let mut rows = q.query([])?;
    let mut moves = Moves::default();
    while let Some(row) = rows.next()? {
        let (key, at): (String, String) = (row.get(0)?, row.get(1)?);
        if let Some(id) = key.strip_prefix(PROJECT_AT) {
            moves.known.insert(id.into(), at);
        } else if let Some(old) = key.strip_prefix(PROJECT_MOVED) {
            moves.moved.insert(old.into(), at);
        }
    }
    Ok(moves)
}

fn save_moves(tx: &Connection, moves: &Moves) -> rusqlite::Result<()> {
    tx.execute(&format!("DELETE FROM meta WHERE {MOVES}"), [])?;
    for (prefix, rows) in [(PROJECT_AT, &moves.known), (PROJECT_MOVED, &moves.moved)] {
        for (name, at) in rows {
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                [&format!("{prefix}{name}"), at],
            )?;
        }
    }
    Ok(())
}

pub(super) fn follow(
    conn: &Connection,
    project: Option<String>,
) -> rusqlite::Result<Option<String>> {
    project.map(|p| Ok(moves(conn)?.follow(&p))).transpose()
}

/// The projects `table` names, an outer folder before one inside it: where
/// `/a/a` goes to `/a`, what `/a/a/a` held must not go along.
fn projects_in(conn: &Connection, table: &str) -> rusqlite::Result<Vec<String>> {
    let mut q = conn.prepare(&format!(
        "SELECT DISTINCT project FROM {table} WHERE project IS NOT NULL ORDER BY project"
    ))?;
    q.query_map([], |r| r.get(0))?.collect()
}
