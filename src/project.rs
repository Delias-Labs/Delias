//! Which project a memory belongs to.
//!
//! The working directory is the obvious answer and the wrong one. Someone with
//! three git worktrees of one repository is working on one project, and giving
//! each worktree its own memory splits what they know in three — you review a
//! branch in `../repo-review`, learn something about the codebase, and the
//! knowledge is invisible from the directory where you write the fix.
//!
//! So a linked worktree resolves to the repository it belongs to. Submodules
//! deliberately do not: a submodule is a different codebase that happens to be
//! checked out inside this one.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The project identity for a directory: the main worktree root of its
/// repository, or the directory itself when it is not in one.
pub fn resolve(dir: &Path) -> PathBuf {
    canonical(&walk_up(dir))
}

/// Resolve `..`, symlinks and the like, so that two spellings of one directory
/// are one project. Relative gitdir entries make this necessary rather than
/// merely tidy: joining `../repo/.git/worktrees/wt` onto the worktree path
/// produces something that names the right directory but does not compare
/// equal to it.
fn canonical(p: &Path) -> PathBuf {
    crate::os::real(p).unwrap_or_else(|_| p.to_path_buf())
}

fn walk_up(dir: &Path) -> PathBuf {
    // The last one of a path of another system is empty: this process's folder.
    let named = |anc: &&Path| !anc.as_os_str().is_empty();
    for anc in dir.ancestors().filter(named) {
        let dot_git = anc.join(".git");

        // The ordinary case: a repository checkout.
        if dot_git.is_dir() {
            return anc.to_path_buf();
        }

        // A linked worktree, a submodule, or anything else that keeps its git
        // directory elsewhere. The file holds one line: `gitdir: <path>`.
        if dot_git.is_file() {
            return match crate::os::read_text(&dot_git)
                .ok()
                .and_then(|s| main_worktree(anc, &s))
            {
                Some(root) => root,
                // Unreadable, unfamiliar, or a submodule: this directory is
                // its own project, which is the safe answer either way.
                None => anc.to_path_buf(),
            };
        }
    }
    dir.to_path_buf()
}

/// `gitdir: /repo/.git/worktrees/review` → `/repo`.
///
/// Returns None for anything that is not a linked worktree, submodules
/// included — their gitdir sits under `.git/modules/` instead.
fn main_worktree(here: &Path, gitdir_line: &str) -> Option<PathBuf> {
    let raw = gitdir_line.trim().strip_prefix("gitdir:")?.trim();
    let raw = crate::os::spelled(raw);
    let path = Path::new(&raw);
    // git writes an absolute path, but a relative one is legal and resolves
    // against the directory holding the `.git` file.
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        here.join(path)
    };

    // .../.git/worktrees/<name> — drop the last two components and check that
    // what remains really is a `.git` directory before trusting it.
    let common = path.parent()?.parent()?;
    (path.parent()?.file_name()? == "worktrees" && common.file_name()? == ".git")
        .then(|| common.parent())
        .flatten()
        .map(Path::to_path_buf)
}

/// `resolve`, for the string form the rest of the system passes around.
pub fn resolve_str(dir: &str) -> String {
    resolve(Path::new(&name(dir)))
        .to_string_lossy()
        .into_owned()
}

/// `dir` as every folder is kept and asked for, whether it is there or not.
fn name(dir: &str) -> String {
    bare(&crate::os::spelled(dir)).to_string()
}

/// A project someone names — an agent's tool call, a request to the API, a
/// shim's directory from when it started — as `resolve` would store it, so a
/// link to a repository is that repository. Only for a directory that exists:
/// one that is gone keeps its name rather than being matched to whatever
/// repository encloses where it was, and a relative path is not resolved
/// against wherever this process happens to run.
///
/// Known limit: what 0.1.3 and earlier kept under a folder that was not there,
/// named with a separator at its end, is found in `delias export` only.
pub fn named(project: &str) -> String {
    let project = name(project);
    let path = Path::new(&project);
    if path.is_absolute() && path.is_dir() {
        resolve_str(&project)
    } else {
        project
    }
}

/// `path` without the separator at its end, which no stored one has but a root.
pub fn bare(path: &str) -> &str {
    match is_root(path) {
        true => path,
        false => path.trim_end_matches(parts(path)),
    }
}

/// Is this a whole disk, or nothing but separators?
fn is_root(path: &str) -> bool {
    let bare = path.trim_end_matches(parts(path));
    bare.is_empty() || Path::new(path).parent().is_none() || is_windows(path) && bare.ends_with(':')
}

/// What parts the names in `path`, on the system it was written on: a store
/// may come from another.
fn parts(path: &str) -> fn(char) -> bool {
    match cfg!(windows) || is_windows(path) {
        true => |c| matches!(c, '/' | '\\'),
        false => |c| c == '/',
    }
}

/// `C:\app` or `\\server\share`, which is no full path anywhere else.
fn is_windows(path: &str) -> bool {
    path.starts_with(r"\\")
        || matches!(path.as_bytes(), [d, b':', b'/' | b'\\', ..] if d.is_ascii_alphabetic())
}

/// A project someone asks to read. The disk is looked at here, before the lock
/// on the store (`Store::to_read`): a mount that hangs holds up one question.
pub struct Asked {
    pub given: String,
    /// Where a save by that name goes, when it is a link and not the folder's
    /// own name.
    pub leads_to: Option<String>,
}

pub fn asked(given: String) -> Asked {
    let given = name(&given);
    let leads_to = (!stands(&given))
        .then(|| named(&given))
        .filter(|to| *to != given);
    Asked { given, leads_to }
}

fn is_dir(path: &str) -> bool {
    Path::new(path).is_dir()
}

/// Where folders were, as far as Delias saw (`Store::arrived`,
/// `Store::relocate`). What still names an old place, a transcript's line, a
/// queued job, a session open since before, is read as the new one.
///
/// A path names different folders over time, so the latest sighting wins: a
/// path is the place of one folder at most, and nobody's old place then.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Moves {
    /// Where each project folder was last seen, by its `identity`.
    pub known: BTreeMap<String, String>,
    /// Every name a moved folder had, and where it is now.
    pub moved: BTreeMap<String, String>,
}

impl Moves {
    /// The folder `id`, or one whose identity cannot be told, is at `place`,
    /// and that is no other's old name.
    ///
    /// Known limit: a plain folder made inside a project by the name of one
    /// that moved out of it is not seen, only the project is. Once it is gone,
    /// what was said in it and not read yet is filed with the one that moved.
    pub fn seen(&mut self, id: Option<String>, place: &str) {
        self.known.retain(|_, at| at != place);
        self.known.extend(id.map(|id| (id, place.to_string())));
        self.moved.remove(place);
    }

    /// The folder at `from` is at `to`, and so is everything inside it.
    pub fn went(&mut self, from: &str, to: &str) {
        let now = |at: &str| moved(from, to, at);
        // Every name of every project that moves, those from before a folder
        // around it moved as well. Its own, not only that folder's: another
        // can take one of the two names.
        let inside = (self.known.values()).filter(|at| below(from, at).is_some());
        let inside: BTreeSet<String> = inside.cloned().chain([from.to_string()]).collect();
        for place in inside {
            let names: Vec<String> = (self.moved.iter())
                .filter_map(|(old, at)| moved(at, old, &place))
                .collect();
            for name in names {
                self.moved.entry(name).or_insert_with(|| place.clone());
            }
            self.moved.insert(place.clone(), place);
        }
        for at in self.moved.values_mut() {
            *at = now(at).unwrap_or_else(|| at.clone());
        }

        let carried: BTreeMap<_, _> = (self.known.iter())
            .filter_map(|(id, at)| Some((id.clone(), now(at)?)))
            .collect();
        self.known
            .retain(|_, at| !carried.values().any(|c| c == at));
        self.known.extend(carried);
    }

    /// `dir` where it is now, when it was moved; as given otherwise.
    pub fn follow(&self, dir: &str) -> String {
        let dir = name(dir);
        match self.renamed(&dir) {
            Some(_) => self.resolve(&dir),
            None => dir,
        }
    }

    /// `resolve_str`, for a working directory that may have moved since.
    pub fn resolve(&self, dir: &str) -> String {
        let dir = name(dir);
        self.project_at(&self.renamed(&dir).unwrap_or(dir))
    }

    /// The project `at` is in, by the name it has now. One whose folder is
    /// gone, nobody knows where, is itself, not the repository around it. Not a
    /// disk that is unplugged: what was on it was not one project.
    pub fn project_at(&self, at: &str) -> String {
        let of = |at: &str| {
            let known = self
                .known
                .values()
                .filter(|known| below(known, at).is_some());
            match known.max_by_key(|known| known.len()) {
                Some(known) if !is_dir(known) && !is_root(known) => known.clone(),
                _ => resolve_str(at),
            }
        };
        let project = of(at);
        // A linked worktree inside a moved repository goes on naming it by
        // its old path until git repairs the link.
        match self.renamed(&project) {
            Some(now) if project != at => of(&now),
            _ => project,
        }
    }

    /// The folder Delias saw that `dir` is or is inside, and where it is now.
    /// Where one is known to be, that is not the old place of another: of two
    /// as long, the last is taken.
    fn nearest(&self, dir: &str) -> Option<(&str, &str)> {
        let known = self.known.values().map(|at| (at, at));
        (self.moved.iter().chain(known))
            .filter(|(from, _)| below(from, dir).is_some())
            .max_by_key(|(from, _)| from.len())
            .map(|(from, to)| (from.as_str(), to.as_str()))
    }

    /// The new name of `dir`, when it moved. Not where the old path leads to
    /// another folder: whatever is there now is itself, and so is what was
    /// deleted inside it.
    fn renamed(&self, dir: &str) -> Option<String> {
        let (from, to) = self.nearest(dir)?;
        let there = |path: &str| canonical(Path::new(path));
        (from != to && (!is_dir(from) || there(from) == there(to)))
            .then(|| moved(from, to, dir))
            .flatten()
    }
}

/// Is a folder there, by that very name? Not where a link to one is, nor where
/// a disk that ignores the case of names has it in another.
pub fn stands(path: &str) -> bool {
    is_dir(path) && canonical(Path::new(path)) == Path::new(path)
}

/// What of `dir` comes after `folder`, when it is that folder or inside it:
/// whole names, so `/a/bc` is not inside `/a/b`.
///
/// Known limit: a folder that is gone and was typed in another letter case
/// (`cd c:\users\me\app`) is taken for another one.
pub fn below<'a>(folder: &str, dir: &'a str) -> Option<&'a str> {
    if dir == folder {
        return Some("");
    }
    // The root of a disk ends in one already.
    dir.strip_prefix(folder.trim_end_matches(parts(folder)))
        .filter(|rest| rest.starts_with(parts(folder)))
}

/// The name of `dir`, inside the folder `from`, once that is at `to`.
pub fn moved(from: &str, to: &str, dir: &str) -> Option<String> {
    Some(match below(from, dir)? {
        "" => to.to_string(),
        rest => {
            let rest = match (is_windows(from), is_windows(to)) {
                (true, false) => rest.replace('\\', "/"),
                (false, true) => rest.replace('/', r"\"),
                _ => rest.to_string(),
            };
            let to = to.trim_end_matches(parts(to));
            crate::os::spelled(&format!("{to}{rest}"))
        }
    })
}

/// Is this the full path of a folder, here or on the system a store was
/// brought from?
pub fn is_full(path: &str) -> bool {
    let named = !path.trim_matches(['/', '\\']).is_empty();
    named && (path.starts_with('/') || is_windows(path))
}

/// A folder that is gone, spelled as `resolve` stored it: the way to it
/// canonical as far as it exists, its own name as given, so that a link left
/// where the folder was is not followed.
pub fn once_at(dir: &Path) -> String {
    let there = dir.ancestors().skip(1).find_map(|above| {
        let real = crate::os::real(above).ok()?;
        Some(real.join(dir.strip_prefix(above).ok()?))
    });
    let there = there.unwrap_or_else(|| dir.to_path_buf());
    crate::os::spelled(&there.to_string_lossy())
}

/// What stays the same about a folder that is renamed or moved on its disk:
/// its inode and when it was made, to the nanosecond. Not the device number,
/// which changes between mounts. `None` where either is not known.
pub fn identity(dir: &str) -> Option<String> {
    let meta = std::fs::metadata(dir).ok().filter(|m| m.is_dir())?;
    let born = meta.created().ok()?;
    let born = born.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    let number = crate::os::number(Path::new(dir)).ok()?;
    (born > 0).then(|| format!("{number}:{born}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Canonical, because `resolve` is: on macOS `/var` is a symlink to
    /// `/private/var`, so a raw temp path would never equal what comes back.
    fn tmp() -> PathBuf {
        let d = crate::store::scratch("delias-proj");
        crate::os::real(&d).unwrap()
    }

    /// The line git writes, with `/` on Windows too.
    fn gitdir(to: &Path) -> String {
        format!("gitdir: {}\n", to.display()).replace('\\', "/")
    }

    /// The ways a full path is written: on Windows git says `C:/app`, its
    /// shell `/c/app`, and some editors `c:\app`.
    fn spellings(own: String) -> Vec<String> {
        let Some((drive, rest)) = own.split_once(r":\") else {
            return vec![own];
        };
        let (drive, slashed) = (drive.to_lowercase(), own.replace('\\', "/"));
        let shell = format!("/{drive}/{}", rest.replace('\\', "/"));
        vec![format!(r"{drive}:\{rest}"), slashed, shell, own]
    }

    #[test]
    fn a_plain_checkout_is_its_own_project() {
        let root = tmp();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("src/deep")).unwrap();
        assert_eq!(resolve(&root.join("src/deep")), root);
        let root = root.to_str().unwrap();
        for deep in spellings(crate::os::under(Path::new(root), "src/deep")) {
            assert_eq!(resolve_str(&deep), root, "{deep}");
        }
    }

    /// Names two folders had in turn, none of them on the disk any more: each
    /// is the later one's, for as long as a name is all there is.
    #[test]
    fn of_two_folders_at_a_path_the_later_has_its_name() {
        let base = tmp();
        let at = |p: &str| crate::os::under(&base, p);
        let after = |steps: &str| {
            let mut moves = Moves::default();
            for step in steps.split("; ") {
                match step.split_once(" -> ") {
                    Some((from, to)) => moves.went(&at(from), &at(to)),
                    // The folder is known by the last letter of its path.
                    None => moves.seen(step.chars().last().map(String::from), &at(step)),
                }
            }
            moves
        };
        for (steps, line, now) in [
            // A project first seen after the folder around it moved.
            ("w; w -> v; v/x; v/x -> out", "w/x/src", "out"),
            // One moved out before that, and another had its name there since.
            ("w/x; w/x -> out; w -> v; v/x; v/x -> z", "w/x", "out"),
            // One made later where the outer folder was.
            ("w; w -> v; w/y", "w/y/src", "w/y"),
            // One that came to the old name of another, and left it.
            ("w/x; w/x -> out; v/y; v -> w; w/y -> w/x", "w/x", "w/x"),
            (
                "w/x; w/x -> out; v/y; v -> w; w/y -> w/x; w -> u",
                "w/x",
                "u/x",
            ),
            ("x; x -> out; v/y; v/y -> x; x -> z", "x", "z"),
        ] {
            assert_eq!(after(steps).resolve(&at(line)), at(now), "{steps}");
        }
        // Two are never in one place.
        let moves = after("v/x; w/y; w/y -> w/x; w -> v");
        assert_eq!(moves.known, BTreeMap::from([("y".into(), at("v/x"))]));
    }

    #[test]
    /// The bug this module exists for: two worktrees of one repository are one
    /// project, and treating them as two silently halves what the agent knows.
    fn a_linked_worktree_resolves_to_its_repository() {
        let base = tmp();
        let repo = base.join("repo");
        let tree = base.join("repo-review");
        std::fs::create_dir_all(repo.join(".git/worktrees/review")).unwrap();
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(
            tree.join(".git"),
            gitdir(&repo.join(".git/worktrees/review")),
        )
        .unwrap();

        assert_eq!(resolve(&tree), repo);
        assert_eq!(resolve(&repo), repo, "and the main one is unaffected");
    }

    #[test]
    /// A submodule is a different codebase that happens to live inside this
    /// one, so it keeps its own memory.
    fn a_submodule_stays_separate() {
        let repo = tmp();
        let sub = repo.join("vendor/lib");
        std::fs::create_dir_all(repo.join(".git/modules/vendor/lib")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(
            sub.join(".git"),
            gitdir(&repo.join(".git/modules/vendor/lib")),
        )
        .unwrap();

        assert_eq!(resolve(&sub), sub);
    }

    #[test]
    /// A repository moved, leaving a link at its old path, and a session
    /// still in that path: what it names is the repository, not the link.
    /// What no longer exists, or is not a path, stays as it was named.
    fn a_named_project_is_the_directory_a_link_points_to() {
        let base = tmp();
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        crate::os::link(&repo, base.join("old-name")).unwrap();
        let s = |p: &Path| p.to_string_lossy().into_owned();

        assert_eq!(named(&s(&base.join("old-name"))), s(&repo));
        assert_eq!(
            named(&s(&base.join("old-name/src"))),
            s(&repo),
            "or below it"
        );
        for inside in spellings(crate::os::under(&repo, "src")) {
            assert_eq!(named(&inside), s(&repo), "{inside}");
        }
        let gone = s(&repo.join("deleted"));
        for named_so in spellings(gone.clone()) {
            assert_eq!(named(&named_so), gone, "not the repository around it");
            let ended = format!("{named_so}{}", std::path::MAIN_SEPARATOR);
            assert_eq!(named(&ended), gone, "a folder with a separator at its end");
        }
        // However it is come by, a folder has one name.
        let (gone, still) = (s(&base.join("gone")), Moves::default());
        let ended = format!("{gone}{}", std::path::MAIN_SEPARATOR);
        for kept in [
            resolve_str(&ended),
            still.resolve(&ended),
            still.follow(&ended),
        ] {
            assert_eq!(kept, gone);
        }
        assert_eq!(named("src"), "src", "a relative path is not this process's");
        assert_eq!(named(""), "");
    }

    #[test]
    fn a_relative_gitdir_is_resolved_against_the_worktree() {
        let base = tmp();
        std::fs::create_dir_all(base.join("repo/.git/worktrees/wt")).unwrap();
        std::fs::create_dir_all(base.join("wt")).unwrap();
        std::fs::write(base.join("wt/.git"), "gitdir: ../repo/.git/worktrees/wt\n").unwrap();

        assert_eq!(resolve(&base.join("wt")), base.join("repo"));
    }

    #[test]
    fn a_directory_outside_any_repository_is_left_alone() {
        let d = tmp();
        assert_eq!(resolve(&d), d);
    }

    /// The root of a disk is written with a separator at its end, and a folder
    /// is not. What moves out of the one or into it has one between names.
    #[test]
    fn what_moves_from_a_root_or_to_one_is_named_in_full() {
        let (root, app) = match cfg!(windows) {
            true => (r"D:\", r"C:\app"),
            false => ("/", "/srv/app"),
        };
        let at = |dir: &str, name: &str| {
            let dir = dir.trim_end_matches(std::path::is_separator);
            format!("{dir}{}{name}", std::path::MAIN_SEPARATOR)
        };
        let some = |s: &str| Some(s.to_string());
        assert_eq!(moved(app, root, app), some(root));
        assert_eq!(moved(app, root, &at(app, "src")), Some(at(root, "src")));
        assert_eq!(moved(root, app, root), some(app));
        assert_eq!(moved(root, app, &at(root, "src")), Some(at(app, "src")));
        assert_eq!(moved(app, root, &format!("{app}le")), None);
        assert_eq!((bare(root), bare(&at(app, ""))), (root, app));
        // Brought from Windows, whatever system this is.
        let (theirs, lib) = (r"C:\app", r"C:\app\vendor\lib");
        assert_eq!(moved(theirs, app, lib), Some(at(&at(app, "vendor"), "lib")));
        assert_eq!(moved(r"C:\", app, lib).unwrap().len(), app.len() + 15);
        assert_eq!(moved(theirs, app, r"C:\apple"), None);
        assert_eq!((bare(r"C:\"), bare(r"C:\app\")), (r"C:\", theirs));
        // And taken there.
        let back = moved("/srv/app", theirs, "/srv/app/vendor/lib");
        assert_eq!(back, some(lib));
        assert_eq!((bare(r"\\"), bare("/")), (r"\\", "/"));
        for (path, full) in [
            ("/srv/app", true),
            (r"C:\app", true),
            ("c:/app", true),
            (r"\\server\share", true),
            ("app", false),
            ("cc:/app", false),
            ("/", false),
            (r"\", false),
            (r"\\", false),
            ("", false),
        ] {
            assert_eq!(is_full(path), full, "{path}");
        }
    }

    /// Only what was in the folder is followed, by whole names, the nearest
    /// move first; a linked worktree that still names its repository by the
    /// old path is that repository; and a folder someone made at the old path
    /// since is itself, with whatever was deleted inside it. What moved to a
    /// place that is gone too is not the repository around that place.
    #[test]
    fn a_moved_folder_is_followed_to_where_it_is() {
        let base = tmp();
        let at = |p: &str| crate::os::under(&base, p);
        std::fs::create_dir_all(base.join("new/.git/worktrees/w")).unwrap();
        std::fs::create_dir_all(base.join("new/trees/w")).unwrap();
        std::fs::create_dir_all(base.join("docs")).unwrap();
        let stale = gitdir(&base.join("old/.git/worktrees/w"));
        std::fs::write(base.join("new/trees/w/.git"), stale).unwrap();
        let mut moves = Moves::default();
        moves.seen(Some("x".into()), &at("lost"));
        moves.went(&at("old"), &at("new"));
        moves.went(&at("old/docs"), &at("docs"));
        moves.went(&at("lost"), &at("new/lost"));

        for (dir, now) in [
            ("old", "new"),
            ("old/src/deep", "new"),
            ("old/trees/w", "new"),
            ("new/trees/w", "new"),
            ("old/docs", "docs"),
            ("older", "older"),
            ("lost/x", "new/lost"),
            ("new/lost", "new/lost"),
        ] {
            for dir in spellings(at(dir)) {
                assert_eq!(moves.resolve(&dir), at(now), "{dir}");
            }
        }
        for dir in spellings(at("old/src")) {
            assert_eq!(moves.follow(&dir), at("new"), "{dir}");
        }
        for inside in spellings(at("new/src")) {
            assert_eq!(moves.follow(&inside), at("new/src"), "nothing moved");
        }

        // A disk that is unplugged was not one project.
        let mut unplugged = Moves::default();
        unplugged.seen(Some("d".into()), r"Q:\");
        assert_eq!(unplugged.resolve(r"Q:\photos"), r"Q:\photos");

        // A name from before a folder moved to a root and from it.
        let mut twice = Moves::default();
        twice.went(r"C:\a", r"Q:\");
        twice.went(r"Q:\b", r"D:\c");
        let now = twice.moved.get(r"C:\a\b");
        assert_eq!(now.map(String::as_str), Some(r"D:\c"));

        // Also where nothing tells which folder it is.
        let mut later = moves.clone();
        later.seen(None, &at("old"));
        assert_eq!(later.follow(&at("old")), at("old"));

        std::fs::create_dir(base.join("old")).unwrap();
        assert_eq!(moves.resolve(&at("old")), at("old"));
        assert_eq!(moves.follow(&at("old/gone")), at("old/gone"));
    }
}
