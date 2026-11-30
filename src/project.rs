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
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn walk_up(dir: &Path) -> PathBuf {
    for anc in dir.ancestors() {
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
    let raw = gitdir_line.trim().strip_prefix("gitdir:")?.trim();
    let path = Path::new(raw);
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

/// Same, for the string form the rest of the system passes around.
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
    let path = Path::new(project);
    if path.is_absolute() && path.is_dir() {
        resolve_str(project)
    } else {
        project.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Canonical, because `resolve` is: on macOS `/var` is a symlink to
    /// `/private/var`, so a raw temp path would never equal what comes back.
    fn tmp() -> PathBuf {
        let d = crate::store::scratch("delias-proj");
        std::fs::canonicalize(&d).unwrap()
    }

    #[test]
    fn a_plain_checkout_is_its_own_project() {
        let root = tmp();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("src/deep")).unwrap();
        assert_eq!(resolve(&root.join("src/deep")), root);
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
            format!("gitdir: {}\n", repo.join(".git/worktrees/review").display()),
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
            format!(
                "gitdir: {}\n",
                repo.join(".git/modules/vendor/lib").display()
            ),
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
        std::os::unix::fs::symlink(&repo, base.join("old-name")).unwrap();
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
}
