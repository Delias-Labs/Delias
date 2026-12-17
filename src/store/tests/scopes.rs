//! Who sees a memory: shelves, scopes, the work view and sharing.

use super::*;
use crate::mode::Mode;

/// Every shelf with and without a project, crossed with every way of
/// naming scopes, by the rows `select` returns — with an argument of the
/// caller's in each branch.
#[test]
fn a_view_selects_its_shelves_and_scopes() {
    let mut s = store();
    for (content, project, kind, scope) in [
        ("a fact", Some("/a"), "semantic", None),
        ("a team fact", Some("/a"), "semantic", Some("team:a")),
        ("a step", Some("/a"), "procedural", None),
        ("b fact", Some("/b"), "semantic", Some("team:b")),
        ("global fact", None, "semantic", None),
        ("global team fact", None, "semantic", Some("team:a")),
    ] {
        let mut n = NewMemory::new(content);
        n.project = project.map(str::to_string);
        n.kind = kind.into();
        n.scope = scope.map(str::to_string);
        s.insert(n).unwrap();
    }
    let seen = |project: Option<&str>, shelf: Shelf, scopes: &Scopes| {
        let view = View {
            project: project.map(str::to_string),
            shelf,
            scopes: scopes.clone(),
        };
        let (sql, args) = view.select("content", "type = ?", &[Value::Text("semantic".into())]);
        let mut stmt = s.conn.prepare(&sql).unwrap();
        let mut got: Vec<String> = stmt
            .query_map(params_from_iter(args.iter()), |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        got.sort();
        got
    };
    use Shelf::*;
    let all = Scopes::All;
    let team_a = Scopes::AnyOf(vec!["team:a".into()]);
    let teams = Scopes::AnyOf(vec!["team:a".into(), "team:b".into()]);
    let none = Scopes::AnyOf(vec![]);
    let unlabelled = Scopes::Is(None);
    let is_b = Scopes::Is(Some("team:b".into()));
    let cases: [(Option<&str>, Shelf, &Scopes, &[&str]); 18] = [
        (
            Some("/a"),
            WithGlobal,
            &all,
            &["a fact", "a team fact", "global fact", "global team fact"],
        ),
        (
            Some("/a"),
            WithGlobal,
            &team_a,
            &["a team fact", "global team fact"],
        ),
        (
            Some("/a"),
            WithGlobal,
            &unlabelled,
            &["a fact", "global fact"],
        ),
        (Some("/a"), Own, &all, &["a fact", "a team fact"]),
        (Some("/a"), Own, &teams, &["a team fact"]),
        (Some("/a"), Own, &is_b, &[]),
        (
            Some("/a"),
            Global,
            &all,
            &["global fact", "global team fact"],
        ),
        (Some("/a"), Global, &none, &[]),
        (Some("/a"), Global, &unlabelled, &["global fact"]),
        (
            None,
            WithGlobal,
            &all,
            &[
                "a fact",
                "a team fact",
                "b fact",
                "global fact",
                "global team fact",
            ],
        ),
        (
            None,
            WithGlobal,
            &teams,
            &["a team fact", "b fact", "global team fact"],
        ),
        (None, WithGlobal, &is_b, &["b fact"]),
        (
            None,
            Own,
            &all,
            &[
                "a fact",
                "a team fact",
                "b fact",
                "global fact",
                "global team fact",
            ],
        ),
        (None, Own, &none, &[]),
        (None, Own, &unlabelled, &["a fact", "global fact"]),
        (None, Global, &all, &["global fact", "global team fact"]),
        (None, Global, &team_a, &["global team fact"]),
        (Some("/nowhere"), Own, &all, &[]),
    ];
    for (project, shelf, scopes, want) in cases {
        assert_eq!(
            seen(project, shelf, scopes),
            want,
            "{project:?} {shelf:?} {scopes:?}"
        );
    }
}

/// A work session reads what is work and the user's pinned rules,
/// whatever label those carry — once each, on the shelves it reads — and
/// no rule still waiting or forgotten.
#[test]
fn a_work_view_is_its_label_and_the_pinned_rules() {
    let mut s = store();
    let mut ids = std::collections::HashMap::new();
    for (content, project, agent, scope) in [
        ("work note", Some("/a"), "claude-code", Some("work:me")),
        ("work note of b", Some("/b"), "claude-code", Some("work:me")),
        ("global work note", None, "claude-code", Some("work:me")),
        ("personal note", Some("/a"), "claude-code", None),
        ("team note", Some("/a"), "claude-code", Some("team:a")),
        ("pin", Some("/a"), RETOLD, None),
        ("pin of b", Some("/b"), RETOLD, None),
        ("team pin", Some("/a"), RETOLD, Some("team:a")),
        ("work pin", Some("/a"), RETOLD, Some("work:me")),
        ("global pin", None, RETOLD, None),
        ("waiting", Some("/a"), RETOLD_CANDIDATE, None),
        ("old pin", Some("/a"), RETOLD, None),
    ] {
        let mut n = NewMemory::new(content);
        n.project = project.map(str::to_string);
        n.agent = agent.into();
        n.scope = scope.map(str::to_string);
        ids.insert(content, s.insert(n).unwrap().id);
    }
    s.forget(&ids["old pin"], false).unwrap();
    let seen = |project: Option<&str>, shelf: Shelf| {
        let filter = ListFilter {
            view: View {
                project: project.map(str::to_string),
                shelf,
                scopes: Scopes::Work("work:me".into()),
            },
            ..Default::default()
        };
        let mut got: Vec<String> = s
            .list(&filter)
            .unwrap()
            .into_iter()
            .map(|m| m.content)
            .collect();
        got.sort();
        got
    };
    let own = ["pin", "team pin", "work note", "work pin"];
    assert_eq!(seen(Some("/a"), Shelf::Own), own);
    assert_eq!(
        seen(Some("/a"), Shelf::WithGlobal),
        [
            "global pin",
            "global work note",
            "pin",
            "team pin",
            "work note",
            "work pin"
        ]
    );
    assert_eq!(
        seen(None, Shelf::Global),
        ["global pin", "global work note"]
    );
    assert_eq!(seen(None, Shelf::WithGlobal).len(), 8, "every project's");
}

#[test]
fn a_scope_label_is_checked_where_it_comes_in() {
    for good in ["person:ana", "team:core", "role-2:a:b", "person:Ана Ш."] {
        assert_eq!(Scope::parse(good).as_deref(), Ok(good));
    }
    let long = format!("person:{}", "x".repeat(201));
    let kind = format!("{}:x", "k".repeat(33));
    for bad in [
        "",
        "person",
        ":ana",
        "person:",
        "Person:ana",
        "team core:x",
        "project:/a",
        "global:x",
        "person:a,b",
        "person:a\nb",
        "person: ana",
        "person:ana ",
        "person: ",
        &long,
        &kind,
    ] {
        assert!(Scope::parse(bad).is_err(), "{bad:?} was let in");
    }
    assert_eq!(
        Scopes::parse_view("team:a,person:b"),
        Ok(Scopes::AnyOf(vec!["team:a".into(), "person:b".into()]))
    );
    assert!(Scopes::parse_view("").is_err());
    assert!(Scopes::parse_view("team:a,").is_err());
}

/// A shared memory is read by the scope it was shared with as well as its
/// own, once, on the shelf it is on, by every kind of reader — and by
/// nobody else, the readers reconcile compares within among them.
#[test]
fn a_shared_memory_is_seen_by_the_scope_it_was_shared_with() {
    let mut s = store();
    let a = put(&mut s, "a note", Some("/a"), Some("team:a"));
    let global = put(&mut s, "a global note", None, Some("team:a"));
    put(&mut s, "a secret", Some("/a"), Some("team:a"));
    put(&mut s, "b note", Some("/a"), Some("team:b"));
    put(&mut s, "work note", Some("/a"), Some("work:me"));
    put(&mut s, "mine", Some("/a"), None);
    let mut pin = NewMemory::new("pin");
    pin.project = Some("/a".into());
    pin.agent = RETOLD.into();
    s.insert(pin).unwrap();
    for with in ["team:b", "work:me"] {
        s.share(&a.id, with).unwrap().unwrap();
        s.share(&global.id, with).unwrap().unwrap();
    }
    let (a, b) = (Some("/a"), Some("/b"));
    use Shelf::*;
    let cases: [(Option<&str>, Shelf, Scopes, &[&str]); 12] = [
        (
            a,
            WithGlobal,
            any_of(&["team:b"]),
            &["a global note", "a note", "b note"],
        ),
        (a, Own, any_of(&["team:b"]), &["a note", "b note"]),
        (a, Global, any_of(&["team:b"]), &["a global note"]),
        (b, WithGlobal, any_of(&["team:b"]), &["a global note"]),
        (
            None,
            WithGlobal,
            any_of(&["team:b"]),
            &["a global note", "a note", "b note"],
        ),
        // Its own and shared with it at once: still one row.
        (
            a,
            WithGlobal,
            any_of(&["team:a", "team:b"]),
            &["a global note", "a note", "a secret", "b note"],
        ),
        (a, WithGlobal, any_of(&["team:c"]), &[]),
        (a, WithGlobal, any_of(&[]), &[]),
        (
            a,
            WithGlobal,
            Scopes::Work("work:me".into()),
            &["a global note", "a note", "pin", "work note"],
        ),
        (
            a,
            Own,
            Scopes::Work("work:me".into()),
            &["a note", "pin", "work note"],
        ),
        (
            a,
            WithGlobal,
            Scopes::Is(Some("team:b".into())),
            &["b note"],
        ),
        (
            a,
            WithGlobal,
            Scopes::All,
            &[
                "a global note",
                "a note",
                "a secret",
                "b note",
                "mine",
                "pin",
                "work note",
            ],
        ),
    ];
    for (project, shelf, scopes, want) in cases {
        let view = View {
            project: project.map(str::to_string),
            shelf,
            scopes,
        };
        assert_eq!(listed(&s, view.clone()), want, "{view:?}");
    }
    // And found, not only listed; a type asked for still narrows it.
    let found = |kind: &str| {
        s.search(
            "note",
            &ListFilter {
                view: View {
                    scopes: any_of(&["team:b"]),
                    ..View::in_project("/a")
                },
                kind: Some(kind.into()),
                ..Default::default()
            },
        )
        .unwrap()
        .len()
    };
    assert_eq!((found("semantic"), found("episodic")), (3, 0));
}

/// A global memory shared with a scope is hidden from it inside a project
/// only by a project memory it is shown too. Its own scope has it hidden
/// either way.
#[test]
fn a_shared_global_memory_is_hidden_only_by_what_the_reader_also_sees() {
    let mut s = store();
    let global = put(&mut s, "answers in english", None, Some("team:a"));
    let mut n = NewMemory::new("answers in russian");
    n.project = Some("/a".into());
    n.scope = Some("team:a".into());
    n.shadows = Some(global.id.clone());
    let local = s.insert(n).unwrap();
    let seen = |s: &Store, scopes: Scopes| {
        listed(
            s,
            View {
                scopes,
                ..View::in_project("/a")
            },
        )
    };
    let readers = [any_of(&["team:b"]), Scopes::Work("work:me".into())];
    for with in ["team:b", "work:me"] {
        s.share(&global.id, with).unwrap().unwrap();
    }
    for r in &readers {
        assert_eq!(seen(&s, r.clone()), ["answers in english"], "{r:?}");
    }
    assert_eq!(seen(&s, any_of(&["team:a"])), ["answers in russian"]);
    for with in ["team:b", "work:me"] {
        s.share(&local.id, with).unwrap().unwrap();
    }
    for r in &readers {
        assert_eq!(seen(&s, r.clone()), ["answers in russian"], "{r:?}");
    }
}

/// Nothing personal, held back, pinned or gone is shared, nor a memory
/// with its own scope; and the grant says who made it and is made once.
#[test]
fn only_a_current_memory_of_a_scope_that_is_not_personal_is_shared() {
    let mut s = store();
    let held: Vec<(Memory, NotShared)> = NEVER_PUSHED
        .iter()
        .map(|agent| (*agent, NotShared::Held))
        .chain([(RETOLD, NotShared::Rule)])
        .map(|(agent, why)| {
            let mut n = team(agent);
            n.agent = agent.into();
            (s.insert(n).unwrap(), why)
        })
        .collect();
    let forgotten = s.insert(team("forgotten")).unwrap();
    s.forget(&forgotten.id, false).unwrap();
    let unlabelled = put(&mut s, "unlabelled", None, None);
    let bob = put(&mut s, "bob's", None, Some("person:bob"));
    let core = s.insert(team("deploys on fridays")).unwrap();
    let cases = [
        (&unlabelled, NotShared::Personal),
        (&bob, NotShared::Personal),
        (&forgotten, NotShared::Gone),
    ];
    for (m, why) in cases.into_iter().chain(held.iter().map(|(m, w)| (m, *w))) {
        assert_eq!(s.share(&m.id, "team:b").unwrap(), Err(why), "{m:?}");
        assert_eq!(s.audience(&m.id).unwrap(), []);
    }
    assert_eq!(
        s.share("no-such-id", "team:b").unwrap(),
        Err(NotShared::Gone)
    );
    assert_eq!(s.share(&core.id, "team:core").unwrap(), Err(NotShared::Own));

    let first = s.share(&core.id, "team:b").unwrap().unwrap();
    assert_eq!(first[0].granted_by, "person:me");
    s.set_person("ana").unwrap();
    s.conn
        .execute("UPDATE memory_audience SET granted_at = 7", [])
        .unwrap();
    let again = s.share(&core.id, "team:b").unwrap().unwrap();
    assert_eq!((again.len(), again[0].granted_at), (1, 7), "{again:?}");
    let both = s.share(&core.id, "team:c").unwrap().unwrap();
    assert_eq!(both[1].granted_by, "person:ana");
}

/// A newer version is shown to whoever the older one was, unless it is
/// held back or a rule of the user's; a discard gives back the older one
/// as it was shown, and unsharing reaches every version.
#[test]
fn a_newer_version_is_shared_as_the_older_was() {
    let mut s = store();
    let seen_by_b = |s: &Store| {
        listed(
            s,
            View {
                scopes: any_of(&["team:b"]),
                ..Default::default()
            },
        )
    };
    let from = |content: &str, agent: &str| {
        let mut n = team(content);
        n.session_id = Some("branch".into());
        n.agent = agent.into();
        n
    };
    let v1 = s.insert(team("the queue is rabbitmq")).unwrap();
    s.share(&v1.id, "team:b").unwrap().unwrap();
    let v2 = s
        .supersede(&v1.id, from("the queue is kafka", "claude-code"))
        .unwrap()
        .unwrap();
    assert_eq!(seen_by_b(&s), ["the queue is kafka"]);
    assert_eq!(s.audience(&v2.id).unwrap(), s.audience(&v1.id).unwrap());
    s.forget_session("branch").unwrap();
    assert_eq!(seen_by_b(&s), ["the queue is rabbitmq"]);

    // Unshared by its newest version, the older one is not shown either
    // once a discard brings it back. Doing it twice is fine.
    let v3 = s
        .supersede(&v1.id, from("the queue is nats", "claude-code"))
        .unwrap()
        .unwrap();
    assert!(s.unshare(&v3.id, "team:b").unwrap());
    assert!(s.unshare(&v3.id, "team:b").unwrap());
    assert!(!s.unshare("no-such-id", "team:b").unwrap());
    s.forget_session("branch").unwrap();
    assert_eq!(s.get(&v1.id).unwrap().unwrap().status, "active");
    assert_eq!(seen_by_b(&s), [""; 0]);

    for agent in NEVER_PUSHED.into_iter().chain([RETOLD]) {
        let old = s.insert(team("the cache is redis")).unwrap();
        s.share(&old.id, "team:b").unwrap().unwrap();
        let new = s
            .supersede(&old.id, from("the cache is valkey", agent))
            .unwrap()
            .unwrap();
        assert_eq!(s.audience(&new.id).unwrap(), [], "{agent}");
        assert_eq!(seen_by_b(&s), [""; 0], "{agent}");
    }
}

/// Made personal, a memory is shown to nobody else; made work again it
/// stays so. A hard forget leaves no grant of any version behind.
#[test]
fn what_becomes_personal_or_is_deleted_is_shared_no_more() {
    let mut s = store();
    let grants = |s: &Store| -> i64 {
        s.conn
            .query_row("SELECT count(*) FROM memory_audience", [], |r| r.get(0))
            .unwrap()
    };
    let m = put(&mut s, "the target is k8s", None, Some("work:me"));
    s.share(&m.id, "team:b").unwrap().unwrap();
    assert!(s.set_label(&m.id, Mode::Work).unwrap());
    assert_eq!(grants(&s), 1, "already work: nothing changes");
    assert!(s.set_label(&m.id, Mode::Personal).unwrap());
    assert_eq!(grants(&s), 0);
    assert!(s.set_label(&m.id, Mode::Work).unwrap());
    assert_eq!(s.audience(&m.id).unwrap(), []);

    s.share(&m.id, "team:b").unwrap().unwrap();
    let mut n = NewMemory::new("the target is nomad");
    n.scope = Some("work:me".into());
    let newer = s.supersede(&m.id, n).unwrap().unwrap();
    assert_eq!(grants(&s), 2);
    assert!(s.set_label(&newer.id, Mode::Personal).unwrap());
    let back = s.get(&m.id).unwrap().unwrap();
    assert_eq!(
        (back.status.as_str(), grants(&s)),
        ("active", 0),
        "the version given back is shown to nobody either"
    );

    s.share(&m.id, "team:b").unwrap().unwrap();
    assert!(s.forget(&m.id, true).unwrap());
    assert_eq!(grants(&s), 0);
}

/// Naming the person, and naming them again, carries the labels memories
/// were shared with and who shared them along, also where a memory was
/// shared with both the old label and the new.
#[test]
fn naming_the_person_renames_who_a_memory_is_shared_with() {
    let mut s = store();
    let m = s.insert(team("deploys on fridays")).unwrap();
    let shown = |s: &Store| -> Vec<(String, String)> {
        s.audience(&m.id)
            .unwrap()
            .into_iter()
            .map(|g| (g.scope, g.granted_by))
            .collect()
    };
    let by = |scopes: &[&str], who: &str| -> Vec<(String, String)> {
        scopes
            .iter()
            .map(|s| (s.to_string(), who.to_string()))
            .collect()
    };
    for with in ["work:me", "work:ana", "team:b"] {
        s.share(&m.id, with).unwrap().unwrap();
    }
    s.set_person("ana").unwrap();
    assert_eq!(shown(&s), by(&["team:b", "work:ana"], "person:ana"));
    for with in ["person:ana", "person:bea", "work:bea"] {
        s.share(&m.id, with).unwrap().unwrap();
    }
    s.set_person("bea").unwrap();
    assert_eq!(
        shown(&s),
        by(&["person:bea", "team:b", "work:bea"], "person:bea")
    );
}

/// A grant alone opens nothing: a memory an older version, which knows of
/// no grants, has since made personal or held back is not read by one.
#[test]
fn a_grant_does_not_open_what_became_personal_without_it() {
    for changed in ["scope='person:ana'", "scope=NULL", "agent='unvouched'"] {
        let mut s = store();
        let m = s.insert(team("deploys on fridays")).unwrap();
        s.share(&m.id, "work:me").unwrap().unwrap();
        let view = View {
            scopes: Scopes::Work("work:me".into()),
            ..Default::default()
        };
        assert!(s.get_in(&view, &m.id).unwrap().is_some());
        s.conn
            .execute(&format!("UPDATE memories SET {changed}"), [])
            .unwrap();
        assert!(s.get_in(&view, &m.id).unwrap().is_none(), "{changed}");
    }
}

/// One memory by its id, as a view sees it: its own scope's, any version;
/// another's only while shared, and only the current one.
#[test]
fn one_memory_is_read_as_the_view_sees_it() {
    let mut s = store();
    let v1 = s.insert(team("deploys on fridays")).unwrap();
    let v2 = s
        .supersede(&v1.id, team("deploys on mondays"))
        .unwrap()
        .unwrap();
    let sees = |s: &Store, scopes: Scopes, id: &str| {
        let view = View {
            scopes,
            ..Default::default()
        };
        s.get_in(&view, id).unwrap().is_some()
    };
    assert!(sees(&s, Scopes::All, &v1.id));
    assert!(sees(&s, any_of(&["team:core"]), &v1.id));
    assert!(!sees(&s, any_of(&["team:b"]), &v2.id));
    s.share(&v2.id, "team:b").unwrap().unwrap();
    assert!(sees(&s, any_of(&["team:b"]), &v2.id));
    // Replaced in its turn, it keeps its grant and is history.
    let v3 = s
        .supersede(&v2.id, team("deploys on tuesdays"))
        .unwrap()
        .unwrap();
    assert!(sees(&s, any_of(&["team:b"]), &v3.id));
    assert!(!sees(&s, any_of(&["team:b"]), &v2.id));
    assert!(!sees(&s, Scopes::All, "no-such-id"));
}

/// Replacing, and filing into history, stay inside a scope however the
/// call arrives: these are the store's own checks, not reconcile's.
#[test]
fn a_memory_is_replaced_only_from_inside_its_scope() {
    let mut s = store();
    let held = s.insert(team("deploys happen on fridays")).unwrap();
    assert!(
        s.supersede(&held.id, NewMemory::new("deploys moved to thursdays"))
            .unwrap()
            .is_none()
    );
    assert!(
        s.record_superseded(NewMemory::new("deploys were on mondays"), &held.id)
            .unwrap()
            .is_none()
    );
    assert_eq!(s.get(&held.id).unwrap().unwrap().status, "active");
    assert_eq!(s.chain(&held.id).unwrap().len(), 1);
    assert!(
        s.supersede(&held.id, team("deploys moved to thursdays"))
            .unwrap()
            .is_some(),
        "and from inside it, it is"
    );
}

/// A pin replaces, and a waiting re-telling re-words, only pins of its
/// own scope — named outright or found by meaning.
#[test]
fn a_pin_replaces_and_rewords_only_pins_of_its_scope() {
    let mut s = store();
    let v = [1.0, 0.0, 0.0];
    let pin = |content: &str, agent: &str, scope: Option<&str>| {
        let mut n = NewMemory::new(content);
        n.kind = "procedural".into();
        n.project = Some("/w".into());
        n.agent = agent.into();
        n.scope = scope.map(str::to_string);
        n
    };
    let theirs = s
        .pin(
            pin("always answer in english", RETOLD, Some("team:core")),
            &v,
            &[],
            &[],
        )
        .unwrap();
    s.pin(
        pin("answer in english, always", RETOLD, None),
        &v,
        std::slice::from_ref(&theirs.id),
        &[],
    )
    .unwrap();
    assert_eq!(s.get(&theirs.id).unwrap().unwrap().status, "active");
    let waiting = s
        .pin(
            pin("english answers, always", RETOLD_CANDIDATE, None),
            &v,
            &[],
            &[],
        )
        .unwrap();
    assert!(
        !s.pins_reworded_by(&waiting.id)
            .unwrap()
            .contains(&theirs.id)
    );
    assert!(s.release(&waiting.id).unwrap());
    assert_eq!(s.get(&theirs.id).unwrap().unwrap().status, "active");
}

/// The three shelves a list can show: one project's own, the global one,
/// and one project as its sessions see it.
#[test]
fn a_list_shows_one_shelf_at_a_time() {
    let mut s = store();
    let mut put = |content: &str, project: Option<&str>| {
        let mut n = NewMemory::new(content);
        n.project = project.map(str::to_string);
        s.insert(n).unwrap();
    };
    put("uses pnpm", Some("/a"));
    put("deploys on fridays", Some("/b"));
    put("prefers short answers", None);
    let shelf = |project: Option<&str>, shelf: Option<Shelf>| {
        let mut got: Vec<String> = s
            .list(&ListFilter {
                view: View {
                    project: project.map(str::to_string),
                    shelf: shelf.unwrap_or(Shelf::Own),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap()
            .into_iter()
            .map(|m| m.content)
            .collect();
        got.sort();
        got
    };
    assert_eq!(shelf(Some("/a"), None), vec!["uses pnpm"]);
    assert_eq!(
        shelf(None, Some(Shelf::Global)),
        vec!["prefers short answers"]
    );
    assert_eq!(
        shelf(Some("/a"), Some(Shelf::WithGlobal)),
        vec!["prefers short answers", "uses pnpm"]
    );
    assert_eq!(shelf(None, None).len(), 3);
}
