//! A project folder that moved, and the memory that follows it.

use super::*;
use crate::store::places::PROJECT_AT;

/// Everything stored under a folder goes where it went, whatever its
/// status, with nothing but its project changed, so a work session is
/// shown what it was; a folder beside it with a name that only looks like
/// its own, read as a pattern or as a prefix, is left alone.
#[test]
fn what_is_stored_under_a_moved_folder_comes_along() {
    let base = crate::os::real(&scratch("delias-moved")).unwrap();
    let at = |p: &str| crate::os::under(&base, p);
    let (old, new) = (at("my_app%"), at("new"));
    for dir in ["new/.git", "new/vendor/lib/.git", "my_app%2", "myXapp%"] {
        std::fs::create_dir_all(base.join(dir)).unwrap();
    }
    let mut s = store();
    let mut save = |content: &str, project: &str, scope: Option<&str>, agent: &str| {
        let mut n = NewMemory::new(content);
        n.project = Some(project.into());
        n.scope = scope.map(str::to_string);
        n.agent = agent.into();
        n.subject = Some(content.into());
        s.insert(n).unwrap().id
    };
    let deep = at("my_app%/trees/gone");
    let lib = at("my_app%/vendor/lib");
    let work = save("a work note", &old, Some("work:me"), "claude-code");
    save("a personal note", &old, None, "claude-code");
    save("a pinned rule", &old, None, RETOLD);
    save("from a worktree", &deep, None, "claude-code");
    save("of the library", &lib, None, "claude-code");
    let dropped = save("a forgotten note", &old, None, "claude-code");
    let first = save("the first wording", &old, None, "claude-code");
    for beside in ["my_app%2", "myXapp%"] {
        save(beside, &at(beside), None, "claude-code");
    }
    let mut second = NewMemory::new("the second wording");
    second.project = Some(old.clone());
    s.supersede(&first, second).unwrap().unwrap();
    s.forget(&dropped, false).unwrap();
    s.share(&work, "team:a").unwrap().unwrap();
    let mut global = NewMemory::new("a global note");
    global.subject = Some("g".into());
    let global = s.insert(global).unwrap().id;
    let mut hides = NewMemory::new("what this project says instead");
    (hides.project, hides.shadows) = (Some(old.clone()), Some(global));
    s.insert(hides).unwrap();
    s.add_sentence(&old, "s1", 100, "never push to main", &[1.0], None)
        .unwrap();
    let passages = "INSERT INTO passages (project, agent, path, start, until, content) \
                    VALUES (?1, 'claude-code', '/t', 0, 1, ?1)";
    for project in [&old, &deep, &at("my_app%2")] {
        s.conn.execute(passages, [project]).unwrap();
    }
    s.conn
        .execute("UPDATE memories SET updated_at = 5", [])
        .unwrap();
    let ask = |p: &str| format!("{}{p}", crate::watcher::AGENT_ASK);
    s.meta_set(&ask(&old), "the stretch").unwrap();
    s.meta_set(&ask(&deep), "another").unwrap();
    s.meta_set(&ask("session:s1"), "a session's").unwrap();

    // Every row with every column but its project, and where it is.
    let rows = |s: &Store| -> Vec<(String, Option<String>)> {
        let sql = format!(
            "SELECT {}, project FROM memories ORDER BY rowid",
            format!("{COLS}, shadows, held_agent")
                .split(", ")
                .filter(|c| *c != "project")
                .map(|c| format!("quote({c})"))
                .collect::<Vec<_>>()
                .join(" || ")
        );
        let mut q = s.conn.prepare(&sql).unwrap();
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.map(Result::unwrap).collect()
    };
    let seen = |s: &Store, project: &str, scopes: Scopes| {
        let scopes = View {
            scopes,
            ..View::in_project(project)
        };
        listed(s, scopes)
    };
    let at_work = || Scopes::Work("work:me".into());
    let before = rows(&s);
    let (all, worked) = (seen(&s, &old, Scopes::All), seen(&s, &old, at_work()));
    assert_eq!(worked, ["a pinned rule", "a work note"]);

    assert!(s.holds_project(&old).unwrap());
    // The seven that are current, and two of the passages.
    assert_eq!(s.relocate(&old, &new).unwrap(), (7, 2));

    let after = rows(&s);
    let moved = |p: &Option<String>| {
        let p = p.clone()?;
        Some(match &p {
            p if *p == lib => at("new/vendor/lib"),
            p if *p == old || *p == deep => new.clone(),
            _ => p,
        })
    };
    let want: Vec<_> = before.iter().map(|(r, p)| (r.clone(), moved(p))).collect();
    assert_eq!(after, want);
    let mut whole = all.clone();
    whole.push("from a worktree".into());
    whole.sort();
    assert_eq!(seen(&s, &new, Scopes::All), whole);
    assert_eq!(seen(&s, &new, at_work()), worked);
    assert_eq!(seen(&s, &new, any_of(&["team:a"])), ["a work note"]);
    assert!(!s.holds_project(&old).unwrap());
    assert!(s.holds_project(&at("my_app%2")).unwrap());
    let said = |p: &str| s.said_before(p, "s2", 9_000, &[1.0], 0.9, 1).unwrap();
    assert!(said(&new).is_some() && said(&old).is_none());
    assert_eq!(
        s.meta_get(&ask(&new)).unwrap().as_deref(),
        Some("the stretch")
    );
    assert_eq!(s.meta_get(&ask(&old)).unwrap(), None);
    assert_eq!(s.meta_get(&ask(&deep)).unwrap(), None);
    assert!(s.meta_get(&ask("session:s1")).unwrap().is_some());
    assert_eq!(hits(&s, "wording").len(), 1, "the index holds what it did");

    // Again is nothing more, and what still names the old place is filed
    // in the new one.
    assert_eq!(s.relocate(&old, &new).unwrap(), (0, 0));
    assert_eq!(rows(&s), after);
    let mut late = NewMemory::new("said by a session open since before");
    late.project = Some(old.clone());
    let late = s.insert(late).unwrap();
    assert_eq!(late.project.as_ref(), Some(&new));
    let restored = Memory {
        id: "from-an-export".into(),
        project: Some(old),
        ..late
    };
    s.import(&[restored]).unwrap();
    let restored = s.get("from-an-export").unwrap().unwrap();
    assert_eq!(restored.project, Some(new));
}

/// A folder is known again wherever it is moved to, and back; what is
/// still at the old path keeps its memory, as does a folder made there
/// after the move.
#[test]
fn a_session_in_a_moved_folder_brings_its_memory() {
    let base = crate::os::real(&scratch("delias-arrived")).unwrap();
    let at = |p: &str| crate::os::under(&base, p);
    let go = |from: &str, to: &str| std::fs::rename(at(from), at(to)).unwrap();
    let mut s = store();
    std::fs::create_dir_all(at("a/.git")).unwrap();
    s.arrived(&at("a")).unwrap();
    put(&mut s, "a note", Some(&at("a")), None);
    let held = |s: &Store, p: &str| listed(s, View::in_project(&at(p)));

    std::fs::create_dir_all(at("other")).unwrap();
    s.arrived(&at("other")).unwrap();
    assert_eq!(held(&s, "a"), ["a note"], "another folder takes nothing");
    // Not even one that passes for it, while it is still there.
    let seen = |p: &str| format!("{PROJECT_AT}{}", crate::project::identity(&at(p)).unwrap());
    s.meta_set(&seen("other"), &at("a")).unwrap();
    s.arrived(&at("other")).unwrap();
    assert_eq!(held(&s, "a"), ["a note"]);

    go("a", "b");
    s.arrived(&at("b")).unwrap();
    assert_eq!(
        (held(&s, "b"), held(&s, "a")),
        (vec!["a note".into()], vec![])
    );

    // Someone starts anew at the old path.
    std::fs::create_dir_all(at("a/.git")).unwrap();
    s.arrived(&at("a")).unwrap();
    put(&mut s, "of the new one", Some(&at("a")), None);
    assert_eq!(held(&s, "a"), ["of the new one"]);
    go("a", "elsewhere");
    s.arrived(&at("elsewhere")).unwrap();
    assert_eq!(held(&s, "elsewhere"), ["of the new one"]);

    go("b", "c");
    s.arrived(&at("c")).unwrap();
    assert_eq!(held(&s, "c"), ["a note"]);
    put(&mut s, "said in b", Some(&at("b")), None);
    assert_eq!(held(&s, "c"), ["a note", "said in b"]);

    go("c", "b");
    s.arrived(&at("b")).unwrap();
    assert_eq!(held(&s, "b"), ["a note", "said in b"]);
    assert_eq!(s.moves().unwrap().follow(&at("c")), at("b"));
    assert_eq!(s.moves().unwrap().follow(&at("b")), at("b"));

    // Three moves on, the first name still leads there, and a folder moved
    // back is where it was, as is one that took the name another had left.
    s.relocate(&at("1"), &at("2")).unwrap();
    s.relocate(&at("2"), &at("3")).unwrap();
    s.relocate(&at("3"), &at("4")).unwrap();
    assert_eq!(s.moves().unwrap().follow(&at("1/x")), at("4/x"));
    s.relocate(&at("4"), &at("other")).unwrap();
    s.relocate(&at("other"), &at("4")).unwrap();
    assert_eq!(s.moves().unwrap().follow(&at("4")), at("4"));
    s.relocate(&at("5"), &at("4")).unwrap();
    s.relocate(&at("6"), &at("5")).unwrap();
    assert_eq!(s.moves().unwrap().follow(&at("5")), at("5"));

    // A link left where it was is the same folder, not one that stayed.
    go("b", "d");
    crate::os::link(at("d"), at("b")).unwrap();
    s.arrived(&at("d")).unwrap();
    assert_eq!(held(&s, "d"), ["a note", "said in b"]);

    // Nor is the same name in another case, on a disk that ignores it.
    if Path::new(&at("D")).is_dir() {
        go("d", "D");
        s.arrived(&at("D")).unwrap();
        assert_eq!(held(&s, "D"), ["a note", "said in b"]);
    }
}

/// Folders on disk, and what is stored under each.
struct Folders {
    base: std::path::PathBuf,
    store: Store,
}

impl Folders {
    fn new(repos: &[&str]) -> Self {
        let base = crate::os::real(&scratch("delias-folders")).unwrap();
        let store = store();
        let mut f = Folders { base, store };
        for repo in repos {
            f.repo(repo);
            f.start(repo);
            f.say(&format!("of {repo}"), repo);
        }
        f
    }
    fn at(&self, p: &str) -> String {
        crate::os::under(&self.base, p)
    }
    fn repo(&self, p: &str) {
        std::fs::create_dir_all(self.base.join(p).join(".git")).unwrap();
    }
    fn go(&self, from: &str, to: &str) {
        std::fs::rename(self.at(from), self.at(to)).unwrap();
    }
    fn start(&self, p: &str) {
        self.store.arrived(&self.at(p)).unwrap();
    }
    /// Saved by a session that names its folder `p`.
    fn say(&mut self, what: &str, p: &str) {
        let project = self.at(p);
        put(&mut self.store, what, Some(&project), None);
    }
    /// The project a transcript's line said in `p` is filed under.
    fn line(&self, p: &str) -> String {
        let at = self.store.moves().unwrap().resolve(&self.at(p));
        let at = Path::new(&at).strip_prefix(&self.base).unwrap();
        at.to_str().unwrap().replace('\\', "/")
    }
    fn held(&self, p: &str) -> Vec<String> {
        listed(&self.store, View::in_project(&self.at(p)))
    }
}

/// The folder moved away and another made at its path before any session
/// showed where the first one went: the memory stays with the path, and
/// goes on with the folder that is there, in whichever of them a session
/// starts, and whether one does in both.
#[test]
fn a_folder_that_took_anothers_path_is_the_one_that_goes_on_from_it() {
    let orders: [&[&str]; 4] = [
        &["app", "app-old"],
        &["app-old", "app"],
        &["app"],
        &["app-old"],
    ];
    for started in orders {
        let mut f = Folders::new(&["app"]);
        f.go("app", "app-old");
        f.repo("app");
        started.iter().for_each(|p| f.start(p));
        f.say("of the new app", "app");
        f.go("app", "app2");
        f.start("app-old");
        f.say("of app-old", "app-old");
        f.start("app2");
        assert_eq!(f.held("app-old"), ["of app-old"], "{started:?}");
        let went = match started.contains(&"app") {
            true => "app2",
            // No session showed which folder it was.
            false => "app",
        };
        assert_eq!(f.held(went), ["of app", "of the new app"], "{started:?}");
    }
}

/// Two folders that swap names swap memories, unless a session starts in
/// each where it is in between.
#[test]
fn two_folders_that_swap_names() {
    for seen in [false, true] {
        let f = Folders::new(&["a", "b"]);
        for (from, to) in [("a", "t"), ("b", "a"), ("t", "b")] {
            f.go(from, to);
            if seen {
                f.start(to);
            }
        }
        ["a", "b"].iter().for_each(|p| f.start(p));
        let (a, b) = if seen { ("b", "a") } else { ("a", "b") };
        assert_eq!(f.held("a"), [format!("of {a}")]);
        assert_eq!(f.held("b"), [format!("of {b}")]);
    }
}

/// A project moved out of a folder that moves as well, in either order, is
/// followed from every name it had, and is never the folder around it.
#[test]
fn a_project_moved_out_of_a_moved_folder_is_not_the_folder() {
    for git in [false, true] {
        for parent_first in [false, true] {
            let mut f = Folders::new(&[]);
            match git {
                true => f.repo("ws"),
                false => std::fs::create_dir_all(f.at("ws")).unwrap(),
            }
            f.repo("ws/app");
            for p in ["ws", "ws/app"] {
                f.start(p);
                f.say(&format!("of {p}"), p);
            }
            f.go("ws", "ws2");
            if parent_first {
                f.start("ws2");
            }
            f.go("ws2/app", "app");
            for gone in ["ws/app/src", "ws2/app/src"] {
                if parent_first {
                    assert_eq!(f.line(gone), "ws2/app", "{git} {gone}");
                }
            }
            f.start("ws2");
            f.start("app");
            f.say("late", "ws/app");
            let case = format!("git: {git}, parent first: {parent_first}");
            assert_eq!(f.held("app"), ["late", "of ws/app"], "{case}");
            assert_eq!(f.held("ws2"), ["of ws"], "{case}");
            assert_eq!(f.line("ws/app/src"), "app", "{case}");
            // However often the folder around it moves on.
            f.go("ws2", "ws3");
            f.start("ws3");
            assert_eq!(f.line("ws/app/src"), "app", "{case}");
            assert_eq!(f.line("ws/lib"), if git { "ws3" } else { "ws3/lib" });
        }
    }
}

/// A second project at a path a first one left is followed as itself when
/// it moves too, before and after a session shows where it went.
#[test]
fn a_second_project_at_a_path_is_not_the_first() {
    let mut f = Folders::new(&["app"]);
    f.go("app", "app-old");
    f.start("app-old");
    f.repo("app");
    f.start("app");
    f.say("of the new app", "app");
    f.go("app", "app2");
    f.say("late", "app");
    assert_eq!(f.line("app/src"), "app");
    assert_eq!(f.held("app"), ["late", "of the new app"]);
    f.start("app2");
    assert_eq!(f.held("app2"), ["late", "of the new app"]);
    assert_eq!(f.held("app-old"), ["of app"]);
}

/// The same folder by a new name, its old one a link to it or only
/// another case of it: what names the old one is filed under the new.
#[test]
fn an_old_name_that_still_leads_there_is_the_new_one() {
    for link in [true, false] {
        let mut f = Folders::new(&["app"]);
        let to = if link { "moved" } else { "App" };
        if !link && !Path::new(&f.at("App")).is_dir() {
            continue;
        }
        f.go("app", to);
        if link {
            crate::os::link(f.at(to), f.at("app")).unwrap();
        }
        f.start(to);
        f.say("late", "app");
        assert_eq!(f.held(to), ["late", "of app"], "link: {link}");
        if link {
            let link = f.at("app");
            std::fs::remove_file(&link)
                .or_else(|_| std::fs::remove_dir(&link))
                .unwrap();
        }
        f.go(to, "app");
        f.start("app");
        f.say("later", to);
        assert_eq!(f.held("app"), ["late", "later", "of app"], "link: {link}");
    }
}

/// A folder back at a path it had left, with no session to show it, while
/// one open since before goes on saving there: that comes along as well
/// when the folder moves on.
#[test]
fn what_was_saved_under_any_name_of_a_folder_comes_along() {
    let mut f = Folders::new(&["a"]);
    f.go("a", "b");
    f.start("b");
    f.go("b", "a");
    f.say("saved while it was back", "a");
    f.go("a", "c");
    f.start("c");
    assert_eq!(f.held("c"), ["of a", "saved while it was back"]);
}

/// The name a folder had is a link to another project now: no folder
/// stands there to keep the memory, and the link leads where it leads.
#[test]
fn a_link_at_the_old_path_to_another_project_keeps_nothing() {
    let mut f = Folders::new(&["app", "other"]);
    f.go("app", "moved");
    crate::os::link(f.at("other"), f.at("app")).unwrap();
    f.start("moved");
    assert_eq!(f.held("moved"), ["of app"]);
    f.start("app");
    let linked = f.line("app");
    f.say("by the link", &linked);
    assert_eq!(f.held("other"), ["by the link", "of other"]);
}

/// Names inside a moved folder: each project there keeps its own when
/// another folder takes the outer one, and a name that was just replaced
/// is not read once more as somebody's old one.
#[test]
fn a_project_inside_a_moved_folder_keeps_its_own_old_names() {
    let mut f = Folders::new(&["c/a/b"]);
    f.start("c");
    f.go("c", "b");
    f.start("b");
    std::fs::create_dir(f.at("c")).unwrap();
    f.start("c");
    f.say("late", "c/a/b");
    assert_eq!(f.held("b/a/b"), ["late", "of c/a/b"]);
    assert_eq!(f.line("c/a/b/src"), "b/a/b");

    f.go("b", "c/a");
    f.start("c/a");
    assert_eq!(f.line("b/b/src"), "c/a/b/src", "not the other project");
}

/// A linked worktree names its repository by the old path, and a session
/// in it is not one in a folder there. Nor is a folder inside a repository,
/// named to the command, a project: once it is gone its lines are the
/// repository's.
#[test]
fn only_a_project_that_is_there_is_seen() {
    let f = Folders::new(&["app"]);
    let link = format!("gitdir: {}", f.at("app/.git/worktrees/wt")).replace('\\', "/");
    std::fs::create_dir_all(f.at("wt")).unwrap();
    std::fs::write(f.at("wt/.git"), link).unwrap();
    f.go("app", "app2");
    f.start("app2");
    f.start("wt");
    assert_eq!(f.line("app/src"), "app2");
    assert_eq!(f.line("wt"), "app2");

    std::fs::create_dir(f.at("app2/sub")).unwrap();
    f.store.relocate(&f.at("gone"), &f.at("app2/sub")).unwrap();
    std::fs::remove_dir(f.at("app2/sub")).unwrap();
    assert_eq!(f.line("gone"), "app2");
}

/// A project moved out of a folder with a link left in its place: what is
/// stored under its name waits for it, wherever the folder goes.
#[test]
fn a_project_moved_out_with_a_link_left_is_found_later() {
    let f = Folders::new(&["ws", "ws/app"]);
    f.go("ws/app", "app");
    crate::os::link(f.at("app"), f.at("ws/app")).unwrap();
    f.go("ws", "ws2");
    f.start("ws2");
    f.go("app", "app2");
    f.start("app2");
    assert_eq!(f.held("app2"), ["of ws/app"]);
    assert_eq!(f.held("ws2"), ["of ws"]);
}

/// A project takes the place of the folder it was in: what is left of a
/// deleted one inside it gets the name it had, and does not go with it.
#[test]
fn a_project_that_takes_the_place_of_its_parent() {
    let f = Folders::new(&["ws/app", "ws/app/app"]);
    std::fs::remove_dir_all(f.at("ws/app/app")).unwrap();
    f.go("ws/app", "out");
    std::fs::remove_dir(f.at("ws")).unwrap();
    f.go("out", "ws");
    f.start("ws");
    assert_eq!(f.held("ws"), ["of ws/app"]);
    assert_eq!(f.held("ws/app"), ["of ws/app/app"]);
}
