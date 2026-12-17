//! What becomes of a candidate beside what is stored.

use super::*;
use crate::extract::compare::{DUPLICATE, RELATED};

/// The behaviour the whole product rests on.
#[test]
fn a_changed_fact_replaces_its_predecessor() {
    let mut s = store();
    let first = candidate("the project budget is $50K", Some("project budget"));
    let out = reconcile(&mut s, &first, as_new(&first), &[]).unwrap();
    assert!(matches!(out, Outcome::Created(_)));

    let second = candidate("the project budget is now $70K", Some("project budget"));
    let out = reconcile(&mut s, &second, as_new(&second), &[]).unwrap();
    let Outcome::Superseded { old, new } = out else {
        panic!("expected a supersede, got {out:?}");
    };

    assert_eq!(s.get(&old).unwrap().unwrap().status, "superseded");
    assert_eq!(s.get(&new).unwrap().unwrap().status, "active");
    // Only the current figure is retrievable.
    let hits = s.search("budget", &ListFilter::default()).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].memory.content.contains("$70K"));
}

/// A pin holds what the user typed; a model's restatement, however sure
/// the verdict, sits beside it rather than over it.
#[test]
fn an_update_never_replaces_a_pin() {
    for agent in [crate::store::RETOLD, crate::store::RETOLD_CANDIDATE] {
        let mut s = store();
        let mut pin = NewMemory::new("всегда отвечай по-русски");
        pin.kind = "semantic".into();
        pin.agent = agent.into();
        let id = s.insert(pin).unwrap().id;
        let now = candidate("Replies to the owner are written in Russian", None);
        let v = Verdict {
            id: id.clone(),
            relation: Relation::Update,
        };
        let out = reconcile(&mut s, &now, as_new(&now), &[v]).unwrap();
        assert!(matches!(out, Outcome::Created(_)), "{agent}: {out:?}");
        assert_eq!(s.get(&id).unwrap().unwrap().status, "active");
    }
}

/// A re-telling waiting for the user is shown to no session. The same
/// rule extracted, or saved by the agent, is stored as its own memory
/// rather than folded into it — and the agent is never asked about it.
#[test]
fn a_waiting_retelling_never_swallows_the_same_rule() {
    let held = |s: &mut Store| {
        let mut m = NewMemory::new("always run the linter before pushing");
        m.kind = "semantic".into();
        m.agent = crate::store::RETOLD_CANDIDATE.into();
        s.insert(m).unwrap().id
    };
    // The same words.
    let mut s = store();
    let id = held(&mut s);
    let same = candidate("always run the linter before pushing", None);
    let out = reconcile(&mut s, &same, as_new(&same), &[]).unwrap();
    assert!(matches!(out, Outcome::Created(_)), "duplicate: {out:?}");
    assert_eq!(s.get(&id).unwrap().unwrap().corroborations, 0);
    // Called the same by a verdict.
    let mut s = store();
    let id = held(&mut s);
    let other = candidate("Lint every change before it is pushed", None);
    let v = Verdict {
        id: id.clone(),
        relation: Relation::Same,
    };
    let out = reconcile(&mut s, &other, as_new(&other), &[v]).unwrap();
    assert!(matches!(out, Outcome::Created(_)), "same: {out:?}");
    // Close enough to ask about, and on the same subject, but never
    // offered as the neighbour.
    let mut s = store();
    let mut m = NewMemory::new("always run the linter before pushing");
    m.subject = Some("linter".into());
    m.agent = crate::store::RETOLD_CANDIDATE.into();
    s.insert(m).unwrap();
    let mut saved = NewMemory::new("always run the linter before each push");
    saved.subject = Some("linter".into());
    saved.source = "mcp".into();
    assert!(gray_question(&s, &saved).unwrap().is_none());
    assert!(matches!(
        remember(&mut s, saved, None).unwrap(),
        Remembered::Done(Outcome::Created(_))
    ));
    // Nor does its being said in the same words keep the agent from
    // being asked about the memory the subject rule would replace.
    let mut s = store();
    held(&mut s);
    let about = |text: &str| {
        let mut m = NewMemory::new(text);
        m.kind = "semantic".into();
        m.subject = Some("linter".into());
        m.source = "mcp".into();
        m
    };
    let real = s.insert(about("the linter runs in CI only")).unwrap().id;
    let saved = about("always run the linter before pushing");
    assert_eq!(gray_question(&s, &saved).unwrap().map(|m| m.id), Some(real));
}

/// The three things words cannot see, each settled by the model's answer.
#[test]
fn the_models_verdict_settles_what_the_rules_cannot() {
    let verdict = |id: &str, relation| Verdict {
        id: id.into(),
        relation,
    };

    // A changed value in other words: the rules keep both as current.
    let mut s = store();
    let was = candidate("CI runs on CircleCI", Some("ci"));
    let id = created(reconcile(&mut s, &was, as_new(&was), &[]).unwrap());
    let now = candidate("Continuous integration moved to GitHub Actions", Some("ci"));
    let v = verdict(&id, Relation::Update);
    let out = reconcile(&mut s, &now, as_new(&now), std::slice::from_ref(&v)).unwrap();
    assert!(matches!(out, Outcome::Superseded { .. }), "{out:?}");

    // A different person under the same subject: the rules erase the
    // first fact; the verdict keeps it.
    let lives = candidate("Caroline lives in Boston", Some("Caroline"));
    let sister = candidate("Caroline's sister lives in Boston", Some("Caroline"));
    let mut s = store();
    created(reconcile(&mut s, &lives, as_new(&lives), &[]).unwrap());
    let out = reconcile(&mut s, &sister, as_new(&sister), &[]).unwrap();
    assert!(
        matches!(out, Outcome::Superseded { .. }),
        "the rule's mistake: {out:?}"
    );
    let mut s = store();
    let id = created(reconcile(&mut s, &lives, as_new(&lives), &[]).unwrap());
    let v = verdict(&id, Relation::Other);
    created(reconcile(&mut s, &sister, as_new(&sister), std::slice::from_ref(&v)).unwrap());
    assert_eq!(s.get(&id).unwrap().unwrap().status, "active");

    // A paraphrase: one memory, better evidenced, not two.
    let mut s = store();
    let kept = candidate("Logs are kept for 30 days", None);
    let id = created(reconcile(&mut s, &kept, as_new(&kept), &[]).unwrap());
    let again = candidate("Log retention is 30 days", None);
    let v = verdict(&id, Relation::Same);
    let out = reconcile(&mut s, &again, as_new(&again), std::slice::from_ref(&v)).unwrap();
    assert_eq!(out, Outcome::Duplicate(id));

    // And an event is never replaced, whatever the model says.
    let mut s = store();
    let mut flaky = candidate("The deploy failed on March 3", None);
    flaky.kind = "episodic".into();
    let id = created(reconcile(&mut s, &flaky, as_new(&flaky), &[]).unwrap());
    let mut again = candidate("The deploy failed on April 14", None);
    again.kind = "episodic".into();
    let v = verdict(&id, Relation::Update);
    created(reconcile(&mut s, &again, as_new(&again), std::slice::from_ref(&v)).unwrap());
}

/// A fact that holds in every project is not replaced by one project's
/// statement: it would silently disappear from all the others.
#[test]
fn an_update_never_retires_a_fact_from_another_scope() {
    let mut s = store();
    let everywhere = candidate("CI runs on CircleCI", Some("ci"));
    let id = created(reconcile(&mut s, &everywhere, as_new(&everywhere), &[]).unwrap());
    let here = candidate("CI now runs on GitHub Actions", Some("ci"));
    let mut new = as_new(&here);
    new.project = Some("/w".into());
    let v = Verdict {
        id: id.clone(),
        relation: Relation::Update,
    };
    created(reconcile(&mut s, &here, new, std::slice::from_ref(&v)).unwrap());
    assert_eq!(s.get(&id).unwrap().unwrap().status, "active");
}

/// A memory in another scope, as an import from a team would bring it.
fn in_team(s: &mut Store, content: &str, subject: Option<&str>) -> String {
    let mut n = as_new(&candidate(content, subject));
    n.scope = Some("team:core".into());
    s.insert(n).unwrap().id
}

/// Reconcile, guard by guard: nothing in another scope is confirmed,
/// replaced, filed under or asked about. Each case is the one a single
/// guard stops; the rest of reconcile would act on it.
#[test]
fn the_same_words_in_another_scope_are_a_new_memory() {
    let mut s = store();
    let team = in_team(&mut s, "Deploys happen on Fridays.", None);
    let c = candidate("Deploys happen on Fridays.", None);
    created(reconcile(&mut s, &c, as_new(&c), &[]).unwrap());
    untouched(&s, &team);
}

#[test]
fn a_same_verdict_on_another_scopes_memory_confirms_nothing() {
    let mut s = store();
    let team = in_team(&mut s, "Deploys happen on Fridays.", None);
    let c = candidate("Friday is the deploy day here.", None);
    let v = Verdict {
        id: team.clone(),
        relation: Relation::Same,
    };
    created(reconcile(&mut s, &c, as_new(&c), &[v]).unwrap());
    untouched(&s, &team);
}

#[test]
fn an_update_verdict_on_another_scopes_memory_replaces_nothing() {
    let mut s = store();
    let team = in_team(&mut s, "Deploys happen on Fridays.", None);
    let c = candidate("Deploys moved to Thursdays.", None);
    let v = Verdict {
        id: team.clone(),
        relation: Relation::Update,
    };
    created(reconcile(&mut s, &c, as_new(&c), &[v]).unwrap());
    untouched(&s, &team);
}

#[test]
fn the_subject_rule_stays_inside_its_scope() {
    let mut s = store();
    let team = in_team(&mut s, "Deploys happen on Fridays.", Some("deploy day"));
    let c = candidate("Deploys happen on Thursdays.", Some("deploy day"));
    created(reconcile(&mut s, &c, as_new(&c), &[]).unwrap());
    untouched(&s, &team);
    // Said earlier than the team's, it is not filed into its history either.
    let mut s = store();
    let team = in_team(&mut s, "Deploys happen on Fridays.", Some("deploy day"));
    let mut old = as_new(&c);
    old.said_at = Some(1);
    created(reconcile(&mut s, &c, old, &[]).unwrap());
    untouched(&s, &team);
}

#[test]
fn nobody_is_asked_about_another_scopes_memory() {
    let mut s = store();
    in_team(&mut s, "Deploys happen on Fridays.", Some("deploy day"));
    let mut n = NewMemory::new("Deploys happen on Thursdays.");
    n.subject = Some("deploy day".into());
    assert!(gray_question(&s, &n).unwrap().is_none());
    let c = candidate("Deploys happen on Thursdays.", Some("deploy day"));
    assert!(gray_neighbours(&s, &c, None, None).unwrap().is_empty());
}

/// Review finding: an "update" that may not act (here: across scopes)
/// must not take away the protection "other" gave another neighbour.
#[test]
fn a_blocked_update_leaves_the_other_neighbour_protected() {
    let mut s = store();
    let global = candidate("The backend CI runs on CircleCI", Some("ci"));
    let global_id = created(reconcile(&mut s, &global, as_new(&global), &[]).unwrap());
    let local = candidate("The backend CI runs on Jenkins", Some("ci"));
    let mut n = as_new(&local);
    n.project = Some("/w".into());
    let local_id = created(reconcile(&mut s, &local, n, &[]).unwrap());

    let now = candidate("The backend CI runs on GitHub Actions", Some("ci"));
    let mut n = as_new(&now);
    n.project = Some("/w".into());
    let verdicts = [
        Verdict {
            id: global_id.clone(),
            relation: Relation::Update,
        },
        Verdict {
            id: local_id.clone(),
            relation: Relation::Other,
        },
    ];
    created(reconcile(&mut s, &now, n, &verdicts).unwrap());
    assert_eq!(s.get(&global_id).unwrap().unwrap().status, "active");
    assert_eq!(s.get(&local_id).unwrap().unwrap().status, "active");
}

/// Reconcile a semantic memory said in `project` (`None`: the global
/// shelf), with the verdicts given.
fn say(
    s: &mut Store,
    content: &str,
    subject: &str,
    project: Option<&str>,
    verdicts: &[Verdict],
) -> Outcome {
    let c = candidate(content, Some(subject));
    let mut n = as_new(&c);
    n.project = project.map(str::to_string);
    reconcile(s, &c, n, verdicts).unwrap()
}

/// Whether a session in `project` is shown memory `id`, asked on every
/// path it reads by: its opening context, a recall and the dashboard's
/// list with the global shelf. They must agree.
fn shown_in(s: &Store, project: &str, id: &str) -> bool {
    let view = View::in_project(project);
    let filter = ListFilter {
        view: view.clone(),
        limit: Some(200),
        ..Default::default()
    };
    let content = s.get(id).unwrap().unwrap().content;
    let reads = [
        s.context_for(&view, 100_000)
            .unwrap()
            .iter()
            .any(|m| m.id == id),
        s.search(&content, &filter)
            .unwrap()
            .iter()
            .any(|h| h.memory.id == id),
        s.list(&filter).unwrap().iter().any(|m| m.id == id),
    ];
    assert!(
        reads.iter().all(|r| *r == reads[0]),
        "{project} reads disagree about {content:?}: {reads:?}"
    );
    reads[0]
}

/// A project memory reconcile would have let replace a global one, but
/// for the shelf, is shown instead of it inside that project only. One
/// that merely shares the global one's subject and type hides nothing,
/// and the global fact said again there is still found as itself.
#[test]
fn inside_a_project_only_what_would_replace_a_global_memory_hides_it() {
    let mut s = store();
    let pnpm = created(say(
        &mut s,
        "The user prefers pnpm for every JavaScript project.",
        "pnpm",
        None,
        &[],
    ));
    created(say(
        &mut s,
        "The pnpm lockfile is committed in this repo.",
        "pnpm",
        Some("/hashlock"),
        &[],
    ));
    assert!(shown_in(&s, "/hashlock", &pnpm));
    let again = say(
        &mut s,
        "The user prefers pnpm for every JavaScript project.",
        "pnpm",
        Some("/hashlock"),
        &[],
    );
    assert_eq!(again, Outcome::Duplicate(pnpm));

    let english = created(say(
        &mut s,
        "The user wants answers in English.",
        "answer language",
        None,
        &[],
    ));
    let russian = created(say(
        &mut s,
        "The user wants answers in Russian.",
        "answer language",
        Some("/hashlock"),
        &[],
    ));
    assert!(!shown_in(&s, "/hashlock", &english));
    assert!(shown_in(&s, "/hashlock", &russian));
    assert!(shown_in(&s, "/elsewhere", &english));
    let global_shelf = ListFilter {
        view: View::exactly(None),
        ..Default::default()
    };
    assert!(
        s.list(&global_shelf)
            .unwrap()
            .iter()
            .any(|m| m.id == english)
    );
    for id in [&english, &russian] {
        assert_eq!(s.get(id).unwrap().unwrap().status, "active");
    }

    // A status note that replaces a global one gives up its hold to do
    // it, as it would on one shelf.
    let tasks = created(say(
        &mut s,
        "The release has three open tasks.",
        "release tasks",
        None,
        &[],
    ));
    let c = candidate("The release has one open task.", Some("release tasks"));
    let mut n = as_new(&c);
    n.project = Some("/hashlock".into());
    n.agent = crate::store::TRANSIENT.into();
    n.held_agent = Some("claude-code".into());
    let note = created(reconcile(&mut s, &c, n, &[]).unwrap());
    assert!(!shown_in(&s, "/hashlock", &tasks));
    assert!(shown_in(&s, "/hashlock", &note));
}

/// The link lives as long as what holds it: each newer version of the
/// project memory carries it, and forgetting that memory, discarding the
/// session that said it, moving it to another project or editing either
/// memory shows the global one again.
#[test]
fn a_global_memory_stays_hidden_only_while_what_replaced_it_holds() {
    let mut s = store();
    let english = created(say(
        &mut s,
        "The user wants answers in English.",
        "answer language",
        None,
        &[],
    ));
    let russian = created(say(
        &mut s,
        "The user wants answers in Russian.",
        "answer language",
        Some("/hashlock"),
        &[],
    ));
    // Too unlike the global wording to replace it on its own account.
    let update = Verdict {
        id: russian.clone(),
        relation: Relation::Update,
    };
    let Outcome::Superseded { new: newer, .. } = say(
        &mut s,
        "Answers here are in Russian, commit messages included.",
        "answer language",
        Some("/hashlock"),
        &[update],
    ) else {
        panic!("the project memory was not replaced");
    };
    assert!(!shown_in(&s, "/hashlock", &english));
    s.forget(&newer, false).unwrap();
    assert!(shown_in(&s, "/hashlock", &english));

    let c = candidate(
        "The user wants answers in Russian.",
        Some("answer language"),
    );
    let mut n = as_new(&c);
    n.project = Some("/beta".into());
    n.session_id = Some("branch".into());
    created(reconcile(&mut s, &c, n, &[]).unwrap());
    assert!(!shown_in(&s, "/beta", &english));
    s.forget_session("branch").unwrap();
    assert!(shown_in(&s, "/beta", &english));

    let gamma = created(say(
        &mut s,
        "The user wants answers in Russian.",
        "answer language",
        Some("/gamma"),
        &[],
    ));
    assert!(!shown_in(&s, "/gamma", &english));
    s.move_to(&gamma, Some("/delta")).unwrap();
    assert!(shown_in(&s, "/gamma", &english));
    assert!(shown_in(&s, "/delta", &english));

    // Rewriting either text undoes the judgment that linked them.
    created(say(
        &mut s,
        "The user wants answers in Russian.",
        "answer language",
        Some("/epsilon"),
        &[],
    ));
    assert!(!shown_in(&s, "/epsilon", &english));
    s.edit(
        &english,
        Some("The user wants answers in German.".into()),
        None,
    )
    .unwrap();
    assert!(shown_in(&s, "/epsilon", &english), "an edited global hid");
    let tabs = created(say(
        &mut s,
        "The user indents code with 2 spaces.",
        "indentation",
        None,
        &[],
    ));
    let zeta = created(say(
        &mut s,
        "The user indents code with 4 spaces.",
        "indentation",
        Some("/zeta"),
        &[],
    ));
    assert!(!shown_in(&s, "/zeta", &tabs));
    s.edit(&zeta, None, Some("whitespace".into())).unwrap();
    assert!(shown_in(&s, "/zeta", &tabs), "an edited override hid");
}

/// The default route: the agent is asked about the global memory and
/// answers "update". Its words need not overlap the global one's — the
/// verdict is what replaces on one shelf, so it is what links here. The
/// guards that stop an update replacing anything stop it linking too.
#[test]
fn an_update_verdict_against_a_global_memory_hides_it_in_the_project() {
    let english = "The user wants every answer, commit and comment in English.";
    let russian = "In Hashlock replies to the user are in Russian.";
    let setup = || {
        let mut s = store();
        let g = created(say(&mut s, english, "language", None, &[]));
        let mut c = candidate(russian, Some("language"));
        c.confidence = 0.95;
        let mut n = as_new(&c);
        n.project = Some("/hashlock".into());
        let update = Verdict {
            id: g.clone(),
            relation: Relation::Update,
        };
        (s, g, c, n, update)
    };

    let (mut s, g, c, n, update) = setup();
    let mine = created(reconcile(&mut s, &c, n, std::slice::from_ref(&update)).unwrap());
    assert!(
        !shown_in(&s, "/hashlock", &g),
        "the update left English shown"
    );
    assert!(shown_in(&s, "/hashlock", &mine));
    assert!(shown_in(&s, "/elsewhere", &g));
    assert_eq!(s.get(&g).unwrap().unwrap().status, "active");

    // Without the verdict the words alone do not make it the same claim.
    let (mut s, g, c, n, _) = setup();
    created(reconcile(&mut s, &c, n, &[]).unwrap());
    assert!(shown_in(&s, "/hashlock", &g), "a shared subject hid one");

    let (mut s, g, c, mut n, update) = setup();
    n.agent = crate::store::UNVOUCHED.into();
    created(reconcile(&mut s, &c, n, &[update]).unwrap());
    assert!(shown_in(&s, "/hashlock", &g), "a held memory hid one");

    let (mut s, g, mut c, mut n, update) = setup();
    (c.kind, n.kind) = ("episodic".into(), "episodic".into());
    created(reconcile(&mut s, &c, n, &[update]).unwrap());
    assert!(shown_in(&s, "/hashlock", &g), "an event hid one");

    let (mut s, g, c, mut n, update) = setup();
    n.said_at = Some(1);
    created(reconcile(&mut s, &c, n, &[update]).unwrap());
    assert!(shown_in(&s, "/hashlock", &g), "an older statement hid one");

    let (mut s, g, c, n, _) = setup();
    let mut theirs = s.get(&g).unwrap().unwrap();
    theirs.id = "00000000-0000-7000-8000-000000000002".into();
    theirs.scope = Some("team:core".into());
    s.import(std::slice::from_ref(&theirs)).unwrap();
    let update = Verdict {
        id: theirs.id.clone(),
        relation: Relation::Update,
    };
    let mine = created(reconcile(&mut s, &c, n, &[update]).unwrap());
    assert!(
        shown_in(&s, "/hashlock", &theirs.id),
        "another scope's memory was hidden"
    );
    // Nor linked, which the read would forgive.
    let link: Option<String> = s
        .conn
        .query_row("SELECT shadows FROM memories WHERE id=?1", [&mine], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(link, None, "linked across scopes");
}

/// What never hides a global memory, each case stopped by one guard: an
/// event, a memory held back, one in another scope, one said before the
/// global one, one whose order against it is unknown, and one the model
/// or the agent called a different fact.
#[test]
fn a_global_memory_is_hidden_by_nothing_reconcile_would_not_replace_it_with() {
    let english = "The user wants answers in English.";
    let russian = "The user wants answers in Russian.";
    let shown = |s: &Store, id: &str| shown_in(s, "/hashlock", id);
    let in_project = |kind: &str| {
        let mut c = candidate(russian, Some("answer language"));
        c.kind = kind.into();
        let mut n = as_new(&c);
        n.project = Some("/hashlock".into());
        (c, n)
    };
    let global = |s: &mut Store, kind: &str| {
        let mut c = candidate(english, Some("answer language"));
        c.kind = kind.into();
        s.insert(as_new(&c)).unwrap().id
    };

    let mut s = store();
    let g = global(&mut s, "episodic");
    let (c, n) = in_project("episodic");
    created(reconcile(&mut s, &c, n, &[]).unwrap());
    assert!(shown(&s, &g), "an event hid one");

    let mut s = store();
    let g = global(&mut s, "semantic");
    let (c, mut n) = in_project("semantic");
    n.agent = crate::store::UNVOUCHED.into();
    created(reconcile(&mut s, &c, n, &[]).unwrap());
    assert!(shown(&s, &g), "a held memory hid a pushed one");
    // Nor does a held memory hide one if it holds a link anyway.
    let (_, mut n) = in_project("semantic");
    n.agent = crate::store::SUBAGENT.into();
    n.shadows = Some(g.clone());
    s.insert(n).unwrap();
    assert!(shown(&s, &g), "a held memory's link hid a pushed one");

    // The team's wording is the newer one, so it is what a lookup across
    // scopes would pick: the link goes to this scope's own.
    let mut s = store();
    let own = global(&mut s, "semantic");
    let mut theirs = s.get(&own).unwrap().unwrap();
    theirs.id = "00000000-0000-7000-8000-000000000001".into();
    theirs.scope = Some("team:core".into());
    theirs.updated_at += 100;
    s.import(&[theirs]).unwrap();
    let team = "00000000-0000-7000-8000-000000000001".to_string();
    let (c, n) = in_project("semantic");
    created(reconcile(&mut s, &c, n, &[]).unwrap());
    assert!(!shown(&s, &own), "this scope's own was left shown");
    assert!(shown(&s, &team), "another scope's memory was hidden");
    // And a link across scopes, however it got there, hides nothing.
    let (_, mut n) = in_project("semantic");
    n.shadows = Some(team.clone());
    s.insert(n).unwrap();
    assert!(shown(&s, &team), "a link across scopes hid a memory");

    let mut s = store();
    let g = global(&mut s, "semantic");
    let (c, mut n) = in_project("semantic");
    n.said_at = Some(1);
    created(reconcile(&mut s, &c, n, &[]).unwrap());
    assert!(shown(&s, &g), "an older statement hid a newer one");

    // Said later, but from a stretch that began before the global one
    // was said: which came first is unknown.
    let mut s = store();
    let mut g = as_new(&candidate(english, Some("answer language")));
    g.said_at = Some(100);
    let g = s.insert(g).unwrap().id;
    let (c, mut n) = in_project("semantic");
    (n.said_from, n.said_at) = (Some(50), Some(200));
    created(reconcile(&mut s, &c, n, &[]).unwrap());
    assert!(shown(&s, &g), "a statement of unknown order hid one");

    let mut s = store();
    let g = global(&mut s, "semantic");
    let (c, n) = in_project("semantic");
    let other = Verdict {
        id: g.clone(),
        relation: Relation::Other,
    };
    created(reconcile(&mut s, &c, n, &[other]).unwrap());
    assert!(shown(&s, &g), "a different fact hid one");
}

/// Review finding: the agent can answer one question, so it is asked
/// about the memory the subject rule would act on — not any neighbour.
#[test]
fn the_agent_is_asked_about_the_memory_the_rules_would_touch() {
    let mut s = store();
    let about = |text: &str, subject: &str| {
        let mut m = NewMemory::new(text);
        m.subject = Some(subject.into());
        m.source = "mcp".into();
        m
    };
    s.insert(about(
        "CI runs on CircleCI for nightly builds",
        "nightly builds",
    ))
    .unwrap();
    let same_subject = s.insert(about("CI runs on CircleCI", "ci")).unwrap().id;
    let Remembered::Ask(asked) =
        remember(&mut s, about("CI now runs on GitHub Actions", "ci"), None).unwrap()
    else {
        panic!("expected a question")
    };
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].id, same_subject);
}

/// Review finding: a same-subject memory that is global, or of another
/// type, is not the one the subject rule acts on — so it is not the one
/// to ask about.
#[test]
fn the_question_names_the_project_memory_not_a_global_namesake() {
    let mut s = store();
    let mem = |text: &str, project: Option<&str>| {
        let mut m = NewMemory::new(text);
        m.subject = Some("ci".into());
        m.project = project.map(str::to_string);
        m.source = "mcp".into();
        m
    };
    s.insert(mem("CI runs on CircleCI", None)).unwrap();
    let local = s.insert(mem("CI runs on Jenkins", Some("/w"))).unwrap().id;
    let Remembered::Ask(asked) = remember(
        &mut s,
        mem("CI now runs on GitHub Actions", Some("/w")),
        None,
    )
    .unwrap() else {
        panic!("expected a question")
    };
    assert_eq!(asked[0].id, local);
}

/// March's plan, processed after May's decision — history distilled
/// late, a backlog read out of order — does not replace it: it joins its
/// version history instead.
#[test]
fn a_fact_said_earlier_never_replaces_one_said_later() {
    let mut s = store();
    let said = |c: &Extracted, at: i64| {
        let mut n = as_new(c);
        n.said_at = Some(at);
        n
    };
    let may = candidate("the project budget is now $70K", Some("project budget"));
    let id = created(reconcile(&mut s, &may, said(&may, 2_000), &[]).unwrap());
    let march = candidate("the project budget is $50K", Some("project budget"));
    let out = reconcile(&mut s, &march, said(&march, 1_000), &[]).unwrap();
    let Outcome::Historical(old) = out else {
        panic!("expected history, got {out:?}");
    };
    assert_eq!(s.get(&id).unwrap().unwrap().status, "active");
    let old = s.get(&old).unwrap().unwrap();
    assert_eq!(
        (old.status.as_str(), old.superseded_by.as_deref()),
        ("superseded", Some(id.as_str()))
    );

    // Said in order, the later one replaces as always.
    let mut s = store();
    let id = created(reconcile(&mut s, &march, said(&march, 1_000), &[]).unwrap());
    let out = reconcile(&mut s, &may, said(&may, 2_000), &[]).unwrap();
    assert!(matches!(out, Outcome::Superseded { .. }), "{out:?}");
    assert_eq!(s.get(&id).unwrap().unwrap().status, "superseded");
}

/// Within one stretch of transcript the order is known: "port 3000",
/// then "no, make it 8080", and the correction replaces it.
#[test]
fn a_correction_in_the_same_stretch_replaces_what_it_corrects() {
    let mut s = store();
    let from_stretch = |c: &Extracted| {
        let mut n = as_new(c);
        n.source_ref = Some("transcript:/p#0".into());
        n.said_from = Some(1_000);
        n.said_at = Some(2_000);
        n
    };
    let first = candidate("the dev server runs on port 3000", Some("dev server port"));
    let id = created(reconcile(&mut s, &first, from_stretch(&first), &[]).unwrap());
    let fixed = candidate("the dev server runs on port 8080", Some("dev server port"));
    let out = reconcile(&mut s, &fixed, from_stretch(&fixed), &[]).unwrap();
    assert!(matches!(out, Outcome::Superseded { .. }), "{out:?}");
    assert_eq!(s.get(&id).unwrap().unwrap().status, "superseded");
}

/// The subject rule, as a real job sees it — with both ends of its
/// batch — keeps an earlier fact as history rather than a second answer.
#[test]
fn a_batch_said_before_the_fact_becomes_its_history() {
    let mut s = store();
    let mut may = as_new(&candidate(
        "the project budget is now $70K",
        Some("project budget"),
    ));
    may.said_at = Some(2_000);
    let id = s.insert(may).unwrap().id;
    let march = candidate("the project budget is $50K", Some("project budget"));
    let mut n = as_new(&march);
    n.said_from = Some(900);
    n.said_at = Some(1_000);
    let out = reconcile(&mut s, &march, n, &[]).unwrap();
    assert!(matches!(out, Outcome::Historical(_)), "{out:?}");
    assert_eq!(s.get(&id).unwrap().unwrap().status, "active");
}

/// A batch that spans the moment another fact was saved cannot say which
/// came first: neither replaces the other.
#[test]
fn a_batch_spanning_the_other_fact_replaces_nothing() {
    let mut s = store();
    let mut saved = as_new(&candidate("standup is on Thursdays", Some("standup")));
    saved.said_at = Some(1_500);
    let id = s.insert(saved).unwrap().id;
    let told = candidate("standup is on Tuesdays", Some("standup"));
    let mut n = as_new(&told);
    n.said_from = Some(1_000);
    n.said_at = Some(2_000);
    let v = Verdict {
        id: id.clone(),
        relation: Relation::Update,
    };
    created(reconcile(&mut s, &told, n, std::slice::from_ref(&v)).unwrap());
    assert_eq!(s.get(&id).unwrap().unwrap().status, "active");
}

/// End to end through the runner: the neighbour is found, the model is
/// asked once, and its answer is applied.
#[test]
fn a_job_asks_about_its_gray_zone_and_acts_on_the_answer() {
    let s = Arc::new(Mutex::new(store()));
    let mut old = NewMemory::new("CI runs on CircleCI");
    old.subject = Some("ci".into());
    old.project = Some("/w".into());
    let old = s.lock().unwrap().insert(old).unwrap().id;

    let path = transcript("gray.jsonl");
    std::fs::write(
        &path,
        "{\"type\":\"user\",\"uuid\":\"u\",\"sessionId\":\"s\",\"message\":{\"role\":\"user\",\"content\":\"we moved CI to GitHub Actions\"}}\n",
    )
    .unwrap();
    let end = std::fs::metadata(&path).unwrap().len();
    s.lock()
        .unwrap()
        .enqueue(
            "extract",
            &serde_json::json!({"path": path, "start": 0, "end": end, "project": "/w"}),
        )
        .unwrap();

    let llm = MockExtractor::returning(vec![candidate(
        "Continuous integration moved to GitHub Actions",
        Some("ci"),
    )]);
    *llm.relations.lock().unwrap() = vec![Relation::Update];
    drain_once(&s, &llm, None).unwrap();
    assert_eq!(
        s.lock().unwrap().get(&old).unwrap().unwrap().status,
        "superseded"
    );

    // A model that answers for the wrong number of pairs is ignored, and
    // the rules decide as before: here, keep both.
    let s2 = Arc::new(Mutex::new(store()));
    let mut old = NewMemory::new("CI runs on CircleCI");
    old.subject = Some("ci".into());
    old.project = Some("/w".into());
    let old = s2.lock().unwrap().insert(old).unwrap().id;
    s2.lock()
        .unwrap()
        .enqueue(
            "extract",
            &serde_json::json!({"path": path, "start": 0, "end": end, "project": "/w"}),
        )
        .unwrap();
    *llm.relations.lock().unwrap() = vec![Relation::Update, Relation::Update, Relation::Update];
    drain_once(&s2, &llm, None).unwrap();
    assert_eq!(
        s2.lock().unwrap().get(&old).unwrap().unwrap().status,
        "active"
    );
    std::fs::remove_file(path).ok();
}

/// Word overlap drops short tokens, numbers included: these read as the
/// same sentence to it, and the new value was once filed as a repeat.
#[test]
fn a_changed_number_is_an_update_not_a_repeat() {
    for (was, now) in [
        (
            "The minimum supported Rust version is 1.75.",
            "The minimum supported Rust version is 1.92.",
        ),
        (
            "The maximum batch size is 24,000 characters.",
            "The maximum batch size is 32,000 characters.",
        ),
    ] {
        let mut s = store();
        let first = candidate(was, Some("limit"));
        reconcile(&mut s, &first, as_new(&first), &[]).unwrap();
        let second = candidate(now, Some("limit"));
        let out = reconcile(&mut s, &second, as_new(&second), &[]).unwrap();
        let Outcome::Superseded { old, .. } = out else {
            panic!("{now}: filed as {out:?}");
        };
        assert_eq!(s.get(&old).unwrap().unwrap().status, "superseded");
    }
}

#[test]
fn restating_a_known_fact_does_not_duplicate_it() {
    let mut s = store();
    let first = candidate("the user prefers pnpm over npm", Some("package manager"));
    reconcile(&mut s, &first, as_new(&first), &[]).unwrap();

    // Same claim, trivially different wording and no subject this time.
    let again = candidate("the user prefers pnpm over npm", None);
    let out = reconcile(&mut s, &again, as_new(&again), &[]).unwrap();
    assert!(matches!(out, Outcome::Duplicate(_)), "got {out:?}");
    assert_eq!(s.list(&ListFilter::default()).unwrap().len(), 1);

    // The second telling is not discarded, it lands on the memory that
    // already holds the claim: one row, but a better-evidenced one.
    let stored = &s.list(&ListFilter::default()).unwrap()[0];
    assert_eq!(stored.corroborations, 1);
    assert!(
        stored.confidence > first.confidence,
        "{} should have risen above {}",
        stored.confidence,
        first.confidence
    );
}

#[test]
/// The bug found on a benchmark: a model naming subjects by person wiped
/// every earlier fact about that person. Different facts about one
/// subject are different facts.
fn different_facts_about_one_subject_coexist() {
    let mut s = store();
    for text in [
        "Caroline is a transgender woman and an artist",
        "Caroline wants to adopt a child",
        "Caroline is putting together an LGBTQ art show",
    ] {
        let c = candidate(text, Some("Caroline"));
        let out = reconcile(&mut s, &c, as_new(&c), &[]).unwrap();
        assert!(matches!(out, Outcome::Created(_)), "{text}: {out:?}");
    }
    assert_eq!(s.list(&ListFilter::default()).unwrap().len(), 3);
}

#[test]
/// Events accumulate. Two camping trips with the same subject are two
/// trips, not one trip that changed.
fn episodes_never_replace_each_other() {
    let mut s = store();
    let a = candidate(
        "Melanie went camping at the beach in June",
        Some("Melanie camping"),
    );
    let b = candidate(
        "Melanie went camping in the mountains in July",
        Some("Melanie camping"),
    );
    for c in [&a, &b] {
        let mut n = as_new(c);
        n.kind = "episodic".into();
        let out = reconcile(&mut s, c, n, &[]).unwrap();
        assert!(matches!(out, Outcome::Created(_)), "{out:?}");
    }
    assert_eq!(s.list(&ListFilter::default()).unwrap().len(), 2);
}

#[test]
/// When the model says what a fact replaces, that is the signal — even if
/// the wording has moved on.
fn a_supersedes_hint_is_honoured() {
    let mut s = store();
    let first = candidate("the project budget is $50K", Some("project budget"));
    reconcile(&mut s, &first, as_new(&first), &[]).unwrap();

    let mut second = candidate(
        "funding was cut to $70K after the review",
        Some("project budget"),
    );
    assert!(
        similarity(&first.content, &second.content) < RELATED,
        "wording alone would not match"
    );
    second.supersedes_hint = Some("the project budget is $50K".into());
    let out = reconcile(&mut s, &second, as_new(&second), &[]).unwrap();
    assert!(matches!(out, Outcome::Superseded { .. }), "{out:?}");
}

#[test]
fn unrelated_facts_coexist() {
    let mut s = store();
    for c in [
        candidate("the user prefers pnpm", Some("package manager")),
        candidate("deploys run on GitHub Actions", Some("ci provider")),
        candidate("the database is Postgres 16", Some("database")),
    ] {
        reconcile(&mut s, &c, as_new(&c), &[]).unwrap();
    }
    assert_eq!(s.list(&ListFilter::default()).unwrap().len(), 3);
}

/// Two projects can hold contradicting facts without either winning.
#[test]
fn the_same_subject_in_another_project_is_a_separate_memory() {
    let mut s = store();
    let a = candidate("the database is Postgres", Some("database"));
    let mut na = as_new(&a);
    na.project = Some("/work/alpha".into());
    reconcile(&mut s, &a, na, &[]).unwrap();

    let b = candidate("the database is MySQL", Some("database"));
    let mut nb = as_new(&b);
    nb.project = Some("/work/beta".into());
    let out = reconcile(&mut s, &b, nb, &[]).unwrap();

    assert!(matches!(out, Outcome::Created(_)), "got {out:?}");
    assert_eq!(s.list(&ListFilter::default()).unwrap().len(), 2);
}

#[test]
fn low_confidence_never_reaches_the_store() {
    let mut s = store();
    let mut weak = candidate("the user might possibly prefer tabs", Some("indentation"));
    weak.confidence = 0.3;
    let out = reconcile(&mut s, &weak, as_new(&weak), &[]).unwrap();
    assert_eq!(out, Outcome::Rejected("below the confidence floor"));
    assert!(s.list(&ListFilter::default()).unwrap().is_empty());
}

#[test]
fn a_subject_with_no_prior_fact_is_simply_inserted() {
    let mut s = store();
    let c = candidate("the user works in Berlin", Some("location"));
    assert!(matches!(
        reconcile(&mut s, &c, as_new(&c), &[]).unwrap(),
        Outcome::Created(_)
    ));
}

#[test]
fn similarity_separates_restatements_from_different_facts() {
    assert!(similarity("the budget is $50K", "the budget is $50K") >= DUPLICATE);
    assert!(
        similarity("the project budget is $50K", "the project budget is $70K") < DUPLICATE,
        "a changed number is a different fact"
    );
    assert!(similarity("uses pnpm", "deploys on GitHub Actions") < 0.2);
    assert_eq!(similarity("", "anything"), 0.0);
}

/// Two memories that each held a key of their own say different things,
/// though both now carry the same marker where the key was.
#[test]
fn a_redacted_key_is_no_evidence_two_memories_agree() {
    // Same subject: a different deploy, not the same claim with a new value.
    let mut s = store();
    let release = candidate(
        &format!("Release workflow uses ghp_{}", "a1B2c3D4e5".repeat(4)),
        Some("deploy token"),
    );
    let release_id = created(reconcile(&mut s, &release, as_new(&release), &[]).unwrap());
    let docs = candidate(
        "Docs site deploy uses [redacted github-token]",
        Some("deploy token"),
    );
    let out = reconcile(&mut s, &docs, as_new(&docs), &[]).unwrap();
    assert!(matches!(out, Outcome::Created(_)), "{out:?}");
    assert_eq!(s.get(&release_id).unwrap().unwrap().status, "active");
    // Staging and production each read their own key: not one fact twice.
    let mut s = store();
    let staging = candidate(
        &format!(
            "Staging deploys read AKIA{} from the vault",
            "Q3EXAMPLE7KEYID9"
        ),
        Some("staging credentials"),
    );
    created(reconcile(&mut s, &staging, as_new(&staging), &[]).unwrap());
    let production = candidate(
        "Production deploys read [redacted aws-access-key] from the vault",
        Some("production credentials"),
    );
    let out = reconcile(&mut s, &production, as_new(&production), &[]).unwrap();
    assert!(matches!(out, Outcome::Created(_)), "{out:?}");
    assert_eq!(s.list(&ListFilter::default()).unwrap().len(), 2);
}

/// A marker stands for a value of its own, whatever its kind: two texts
/// or two subjects that differ only in the key they held are not known
/// to be one fact.
#[test]
fn a_marker_is_never_a_word_two_memories_share() {
    // A change of host, not the same fact said again.
    let mut s = store();
    let github = candidate("CI pushes with [redacted github-token]", None);
    created(reconcile(&mut s, &github, as_new(&github), &[]).unwrap());
    let gitlab = candidate("CI pushes with [redacted gitlab-token]", None);
    created(reconcile(&mut s, &gitlab, as_new(&gitlab), &[]).unwrap());
    // A subject that held a key is not the topic of another that did:
    // the subject rule leaves the first standing.
    let mut s = store();
    let subject = Some("bot [redacted github-token]");
    let first = candidate("Release tags are pushed by the deploy bot", subject);
    let first_id = created(reconcile(&mut s, &first, as_new(&first), &[]).unwrap());
    let next = candidate(
        "Release tags are pushed by the deploy bot from now on",
        subject,
    );
    created(reconcile(&mut s, &next, as_new(&next), &[]).unwrap());
    assert_eq!(s.get(&first_id).unwrap().unwrap().status, "active");
    // Nor is the saving agent asked about a memory on that alone.
    let mut s = store();
    let mut stored = NewMemory::new("Deploys are frozen in December, ask Ana");
    stored.subject = Some("bot [redacted github-token]".into());
    s.insert(stored).unwrap();
    let mut saved = NewMemory::new("Docs deploys happen on Fridays");
    saved.kind = "episodic".into();
    saved.subject = Some("bot [redacted github-token]".into());
    saved.source = "mcp".into();
    assert!(gray_question(&s, &saved).unwrap().is_none());
}
