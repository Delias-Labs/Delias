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

use crate::os::canonical;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The project identity for a directory: the main worktree root of its
/// repository, or the directory itself when it is not in one.
///
/// Canonical, so that two spellings of one directory are one project. Relative
/// gitdir entries make this necessary rather than merely tidy: joining
/// `../repo/.git/worktrees/wt` onto the worktree path produces something that
/// names the right directory but does not compare equal to it.
pub fn resolve(dir: &Path) -> PathBuf {
    canonical(&walk_up(dir))
}

fn walk_up(dir: &Path) -> PathBuf {
    for anc in dir.ancestors().filter(|anc| crate::os::may_look(anc)) {
        let dot_git = anc.join(".git");

        // The ordinary case: a repository checkout.
        if dot_git.is_dir() {
            return anc.to_path_buf();
        }

        // A linked worktree, a submodule, or anything else that keeps its git
        // directory elsewhere. The file holds one line: `gitdir: <path>`.
        if dot_git.is_file() {
            return match std::fs::read_to_string(&dot_git)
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
    let raw = crate::os::spelled(gitdir_line.trim().strip_prefix("gitdir:")?.trim());
    let raw = Path::new(&raw);
    // `/mnt/c/repo`, which git in WSL wrote, is a folder of another system.
    if raw.has_root() && !raw.is_absolute() {
        return None;
    }
    // git writes an absolute path, but a relative one is legal and resolves
    // against the directory holding the `.git` file.
    let path = here.join(raw);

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
    resolve(Path::new(dir)).to_string_lossy().into_owned()
}

/// A project someone names — an agent's tool call, a request to the API, a
/// shim's directory from when it started — as `resolve` would store it, so a
/// link to a repository is that repository. Only for a directory that exists:
/// one that is gone keeps its name rather than being matched to whatever
/// repository encloses where it was, and a relative path is not resolved
/// against wherever this process happens to run.
pub fn named(project: &str) -> String {
    let project = crate::os::spelled(project);
    let path = Path::new(&project);
    if path.is_absolute() && is_dir(&project) {
        resolve_str(&project)
    } else {
        project
    }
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
    let leads_to = (!stands(&given))
        .then(|| named(&given))
        .filter(|to| *to != given);
    Asked { given, leads_to }
}

pub fn is_dir(path: &str) -> bool {
    crate::os::may_look(Path::new(path)) && Path::new(path).is_dir()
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
        let now = |at: &str| Some(format!("{to}{}", below(from, at)?));
        // Every name of every project that moves, those from before a folder
        // around it moved as well. Its own, not only that folder's: another
        // can take one of the two names.
        let inside = (self.known.values()).filter(|at| below(from, at).is_some());
        let inside: BTreeSet<String> = inside.cloned().chain([from.to_string()]).collect();
        for place in inside {
            let names: Vec<String> = (self.moved.iter())
                .filter_map(|(old, at)| Some(format!("{old}{}", below(at, &place)?)))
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
        // A folder at a network address, not asked about, is never known to be
        // gone. One of another system is.
        let ask = |place: &str| {
            let place = Path::new(place);
            crate::os::may_look(place) || !place.is_absolute()
        };
        self.known.retain(|_, at| ask(at));
        self.moved.retain(|from, _| ask(from));
    }

    /// `dir` where it is now, when it was moved; as given otherwise.
    pub fn follow(&self, dir: &str) -> String {
        let dir = crate::os::spelled(dir);
        match self.renamed(&dir) {
            Some(_) => self.resolve(&dir),
            None => dir,
        }
    }

    /// `resolve_str`, for a working directory that may have moved since.
    pub fn resolve(&self, dir: &str) -> String {
        let dir = crate::os::spelled(dir);
        self.project_at(&self.renamed(&dir).unwrap_or(dir))
    }

    /// The project `at` is in, by the name it has now. One whose folder is
    /// gone, nobody knows where, is itself, not the repository around it.
    pub fn project_at(&self, at: &str) -> String {
        let of = |at: &str| {
            let known = self
                .known
                .values()
                .filter(|known| below(known, at).is_some());
            match known.max_by_key(|known| known.len()) {
                Some(known) if !is_dir(known) => known.clone(),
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
    /// as long, the one written so is taken, and then the last.
    fn nearest(&self, dir: &str) -> Option<(&str, &str)> {
        let known = self.known.values().map(|at| (at, at));
        (self.moved.iter().chain(known))
            .filter(|(from, _)| below(from, dir).is_some())
            .max_by_key(|(from, _)| (from.len(), dir.starts_with(from.as_str())))
            .map(|(from, to)| (from.as_str(), to.as_str()))
    }

    /// The new name of `dir`, when it moved. Not where the old path leads to
    /// another folder: whatever is there now is itself, and so is what was
    /// deleted inside it.
    fn renamed(&self, dir: &str) -> Option<String> {
        let (from, to) = self.nearest(dir)?;
        let there = |path: &str| canonical(Path::new(path));
        (from != to && (!is_dir(from) || there(from) == there(to)))
            .then(|| format!("{to}{}", &dir[from.len()..]))
    }
}

/// Is a folder there, by that very name? Not where a link to one is, nor where
/// a disk that ignores the case of names has it in another: the store compares
/// letter by letter.
pub fn stands(path: &str) -> bool {
    is_dir(path) && canonical(Path::new(path)).as_os_str() == path
}

/// What of `dir` comes after `folder`, when it is that folder or inside it:
/// whole names, so `/a/bc` is not inside `/a/b`. Windows has a session work in
/// the folder as it was typed, in capitals or not.
/// Known limit: of capitals, only those of A to Z.
pub fn below<'a>(folder: &str, dir: &'a str) -> Option<&'a str> {
    let (start, rest) = dir.split_at_checked(folder.len())?;
    let same = start == folder || cfg!(windows) && start.eq_ignore_ascii_case(folder);
    (same && (rest.is_empty() || rest.starts_with(std::path::is_separator))).then_some(rest)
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
    there.to_string_lossy().into_owned()
}

/// What stays the same about a folder that is renamed or moved on its disk:
/// its number and when it was made, as exactly as the disk keeps it. Not the
/// device number, which changes between mounts. `None` where either is not known.
pub fn identity(dir: &str) -> Option<String> {
    let there = is_dir(dir).then(|| crate::os::stat(Path::new(dir)));
    let meta = there?.ok()?;
    let born = meta.created().ok()?;
    let born = born.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    (born > 0).then(|| format!("{}:{born}", meta.number))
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

    #[test]
    fn a_plain_checkout_is_its_own_project() {
        let root = tmp();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("src/deep")).unwrap();
        assert_eq!(resolve(&root.join("src/deep")), root);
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

    /// None of these folders is on the disk, so nothing but the name says it.
    #[cfg(windows)]
    #[test]
    fn a_folder_that_is_gone_has_one_name_too() {
        let mut moves = Moves::default();
        moves.seen(Some("x".into()), r"C:\w\x");
        for src in [
            r"C:\w\x\src",
            r"c:\w\x\src",
            r"\\?\C:\w\x\src",
            "C:/w/x/src",
            "/c/w/x/src",
        ] {
            assert_eq!(moves.resolve(src), r"C:\w\x");
            assert_eq!(moves.follow(src), r"C:\w\x\src");
            assert_eq!(named(src), r"C:\w\x\src");
        }
        moves.went(r"C:\w\x", r"C:\w\out");
        assert_eq!(moves.resolve("/c/W/X/src"), r"C:\w\out");
        for other in [r"\\server\share", "/work/app", "/1/app", "c:app", "/c", ""] {
            assert_eq!(crate::os::spelled(other), other);
        }
    }

    /// Named through a link by an address every administrator can open: a look,
    /// on CI's machine too, would find the repository by its real name.
    #[cfg(windows)]
    #[test]
    fn a_network_address_is_a_name_and_no_question_to_its_server() {
        let base = tmp();
        std::fs::create_dir_all(base.join("repo/.git")).unwrap();
        std::fs::create_dir_all(base.join("repo/src")).unwrap();
        std::os::windows::fs::symlink_dir("repo", base.join("link")).unwrap();
        let src = base
            .join(r"link\src")
            .to_string_lossy()
            .replacen(':', "$", 1);
        let src = format!(r"\\localhost\{src}");
        for name in [src.clone(), src.replace('\\', "/")] {
            assert_eq!(named(&name), src);
            assert_eq!(Moves::default().resolve(&name), src);
        }
        assert!(!is_dir(&src));
        let store = crate::store::Store::open(&base.join("t.db")).unwrap();
        store.arrived(&src).unwrap();
        assert_eq!(store.moves().unwrap(), Moves::default());
        // Nor is it taken for gone: a project there now is not the one that
        // moved away, and each in a folder that came there is its own.
        assert_eq!(identity(&src), None);
        let mut moves = Moves::default();
        moves.went(&src, r"C:\elsewhere");
        assert_eq!(moves.resolve(&src), src);
        moves.seen(Some("work".into()), r"C:\gone\work");
        moves.went(r"C:\gone\work", r"\\s\x\work");
        assert_eq!(moves.resolve(r"C:\gone\work\app"), r"\\s\x\work\app");
        assert_eq!(resolve_str(r"\\s\x\a\..\b"), r"\\s\x\b");
        assert_eq!(resolve_str("/home/jo/app"), "/home/jo/app");
        for name in [r"\\?\UNC\s\x", r"\\.\UNC\s\x", r"\??\UNC\s\x"] {
            assert!(!crate::os::may_look(Path::new(name)), "{name}");
        }
        assert!(crate::os::may_look(Path::new(r"\\?\C:\x")));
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
        if cfg!(windows) {
            let wsl = "gitdir: /mnt/c/repo/.git/worktrees/review\n";
            std::fs::write(tree.join(".git"), wsl).unwrap();
            assert_eq!(resolve(&tree), tree);
        }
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
        let gone = s(&repo.join("deleted"));
        assert_eq!(named(&gone), gone, "not the repository around it");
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
        ] {
            assert_eq!(moves.resolve(&at(dir)), at(now), "{dir}");
        }
        assert_eq!(moves.follow(&at("old/src")), at("new"));
        let inside = at("new/src");
        assert_eq!(
            moves.follow(&inside),
            inside,
            "as given where nothing moved"
        );

        // Also where nothing tells which folder it is.
        let mut later = moves.clone();
        later.seen(None, &at("old"));
        assert_eq!(later.follow(&at("old")), at("old"));

        std::fs::create_dir(base.join("old")).unwrap();
        assert_eq!(moves.resolve(&at("old")), at("old"));
        assert_eq!(moves.follow(&at("old/gone")), at("old/gone"));
    }
}
