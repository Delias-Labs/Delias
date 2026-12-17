//! A session's mode, what it is shown and what it labels, and discarding it.

use super::*;
use crate::mode::{Choice, MODES_USED, Mode, PROMPT_SLACK_MS, SESSION_MODE, SessionMode};

/// A memory keeps the mode it was saved in: switching a session back and
/// forth relabels nothing it saved, in either direction, and gives back
/// nothing it replaced. The log answers which mode it was in when. A
/// fork starts in its parent's mode.
#[test]
fn switching_a_session_never_relabels_what_it_saved() {
    let mut s = store();
    let saved_in = |s: &mut Store, content: &str, session: &str| {
        let who = Who {
            session: Some(session.into()),
            ..Default::default()
        };
        let mut n = NewMemory::new(content);
        n.session_id = Some(session.into());
        n.scope = s.label_of(&who).unwrap();
        s.insert(n).unwrap()
    };
    let label = |s: &Store, id: &str| s.get(id).unwrap().unwrap().scope;
    let work = Some("work:me".to_string());
    let mode = |s: &Store, session: &str| {
        s.mode_of(&Who {
            session: Some(session.into()),
            hint: None,
            among: Vec::new(),
        })
        .unwrap()
    };
    assert_eq!(mode(&s, "w1"), SessionMode::DEFAULT, "nobody chose");
    let tick = || {
        std::thread::sleep(std::time::Duration::from_millis(3));
        let t = now_ms();
        std::thread::sleep(std::time::Duration::from_millis(3));
        t
    };

    let t_personal = tick();
    let personal = saved_in(&mut s, "the user likes tea", "s2");
    assert_eq!(
        s.set_session_mode("s2", Choice::Work).unwrap().mode,
        Mode::Work
    );
    let t_work = tick();
    let at_work = saved_in(&mut s, "the deploy target is k8s", "s2");
    // In work, it replaces another work session's fact.
    s.set_session_mode("w1", Choice::Work).unwrap();
    let theirs = saved_in(&mut s, "the queue is rabbitmq", "w1");
    let mut newer = NewMemory::new("the queue is kafka");
    newer.session_id = Some("s2".into());
    newer.scope = work.clone();
    s.supersede(&theirs.id, newer).unwrap().unwrap();
    assert_eq!(
        s.set_session_mode("s2", Choice::Personal).unwrap(),
        SessionMode::DEFAULT
    );
    let t_back = tick();
    let back = saved_in(&mut s, "the user cycles to work", "s2");

    assert_eq!(label(&s, &personal.id), None, "personal stays personal");
    assert_eq!(label(&s, &at_work.id), work, "work stays work");
    assert_eq!(label(&s, &back.id), None);
    assert_eq!(
        s.get(&theirs.id).unwrap().unwrap().status,
        "superseded",
        "leaving work gives nothing back"
    );
    assert_eq!(s.mode_at("s2", t_personal).unwrap(), SessionMode::DEFAULT);
    assert_eq!(s.mode_at("s2", t_work).unwrap().mode, Mode::Work);
    assert_eq!(s.mode_at("s2", t_back).unwrap(), SessionMode::DEFAULT);
    assert_eq!(
        s.mode_at("never-switched", t_work).unwrap(),
        SessionMode::DEFAULT
    );
    // Off keeps the view and records the choice, and when.
    let m = s.set_session_mode("w1", Choice::Off).unwrap();
    assert_eq!((m.mode, m.record), (Mode::Work, false));
    let t_off = tick();
    assert!(!s.mode_at("w1", t_off).unwrap().record);
    assert!(s.mode_at("w1", t_work).unwrap().record);

    // A session chosen work by an earlier version, with no log, reads as
    // work before its first switch here.
    s.meta_set(&format!("{SESSION_MODE}old"), "work").unwrap();
    let t_old = tick();
    assert_eq!(s.mode_at("old", t_old).unwrap().mode, Mode::Work);
    s.set_session_mode("old", Choice::Personal).unwrap();
    assert_eq!(s.mode_at("old", t_old).unwrap().mode, Mode::Work);
    assert_eq!(
        s.mode_at("old", now_ms() + 1).unwrap(),
        SessionMode::DEFAULT
    );

    s.meta_set(&format!("{}fork", crate::watcher::FORKED_FROM), "w1")
        .unwrap();
    assert_eq!(
        mode(&s, "fork"),
        mode(&s, "w1"),
        "a fork starts as its parent"
    );
    let hinted = Who {
        session: Some("fork".into()),
        hint: Some(Choice::Personal),
        among: Vec::new(),
    };
    assert_eq!(
        s.mode_of(&hinted).unwrap(),
        SessionMode::DEFAULT,
        "the env first"
    );
    let chosen = Who {
        session: Some("w1".into()),
        hint: Some(Choice::Personal),
        among: Vec::new(),
    };
    assert_eq!(
        s.mode_of(&chosen).unwrap(),
        mode(&s, "w1"),
        "a choice beats the env"
    );
    assert!(s.meta_get(MODES_USED).unwrap().is_some());
}

/// A fork that never chose a mode reads its parent's log: its copied
/// history was said in the parent's modes as they were then, so a
/// summary retelling it is not read as one mode throughout. Choosing,
/// it starts its own log from its parent's.
#[test]
fn a_fork_reads_its_parents_modes_as_they_were() {
    let mut s = store();
    let tick = || {
        std::thread::sleep(std::time::Duration::from_millis(3));
        let t = now_ms();
        std::thread::sleep(std::time::Duration::from_millis(3));
        t
    };
    let t_personal = tick();
    s.set_session_mode("par", Choice::Work).unwrap();
    let t_work = tick();
    s.meta_set(&format!("{}fork", crate::watcher::FORKED_FROM), "par")
        .unwrap();
    assert_eq!(s.mode_at("fork", t_personal).unwrap(), SessionMode::DEFAULT);
    assert_eq!(s.mode_at("fork", t_work).unwrap().mode, Mode::Work);
    assert_eq!(s.modes_between("fork", 0, t_work).unwrap().len(), 2);
    s.set_session_mode("fork", Choice::Off).unwrap();
    assert_eq!(s.mode_at("fork", t_personal).unwrap(), SessionMode::DEFAULT);
    assert_eq!(s.mode_at("fork", t_work).unwrap().mode, Mode::Work);
    assert!(!s.mode_at("fork", now_ms() + 1).unwrap().record);
}

/// "Make this personal: …" said in a work session is a line before the
/// agent's tool call, so its switch from work to personal is logged from
/// that prompt; its switch to work keeps its own time.
#[test]
fn the_agents_switch_from_work_to_personal_starts_at_the_prompt_that_asked() {
    let mut s = store();
    s.set_session_mode("a", Choice::Work).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    s.note_prompt("a").unwrap();
    let asked = now_ms();
    std::thread::sleep(std::time::Duration::from_millis(20));
    s.set_session_mode_by_agent("a", Choice::Personal).unwrap();
    assert_eq!(s.mode_at("a", asked).unwrap(), SessionMode::DEFAULT);

    s.note_prompt("b").unwrap();
    let asked = now_ms();
    std::thread::sleep(std::time::Duration::from_millis(20));
    s.set_session_mode_by_agent("b", Choice::Work).unwrap();
    assert_eq!(s.mode_at("b", asked).unwrap(), SessionMode::DEFAULT);
    assert_eq!(s.mode_at("b", now_ms()).unwrap().mode, Mode::Work);
}

/// A switch to off by the agent's tool is logged from the last prompt,
/// so the line that asked for it reads as not recording; anyone else's
/// keeps its own time; and none is logged before the last switch.
#[test]
fn the_agents_switch_to_off_starts_at_the_prompt_that_asked() {
    let mut s = store();
    // Before the prompt is noted: the asking line is never later than it.
    let asked = now_ms();
    s.note_prompt("a").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    s.set_session_mode_by_agent("a", Choice::Off).unwrap();
    assert!(!s.mode_at("a", asked).unwrap().record, "the asking line");
    assert!(s.mode_at("a", asked - PROMPT_SLACK_MS - 1).unwrap().record);

    s.note_prompt("b").unwrap();
    let asked = now_ms();
    std::thread::sleep(std::time::Duration::from_millis(20));
    s.set_session_mode("b", Choice::Off).unwrap();
    assert!(s.mode_at("b", asked).unwrap().record, "its own time");

    s.note_prompt("c").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let between = now_ms();
    std::thread::sleep(std::time::Duration::from_millis(5));
    s.set_session_mode("c", Choice::Work).unwrap();
    s.set_session_mode_by_agent("c", Choice::Off).unwrap();
    assert_eq!(
        s.modes_between("c", 0, between).unwrap(),
        vec![SessionMode::DEFAULT],
        "not logged before the switch to work"
    );
    assert!(!s.mode_at("c", now_ms() + 1).unwrap().record);
    // Back on: the agent's tool keeps its own time there.
    s.set_session_mode_by_agent("c", Choice::Work).unwrap();
    assert!(s.mode_at("c", now_ms() + 1).unwrap().record);
}

/// A person moves one current memory between personal and work; history
/// and the user's own rules stay where they are.
#[test]
fn a_person_moves_one_memory_between_personal_and_work() {
    let mut s = store();
    let label = |s: &Store, id: &str| s.get(id).unwrap().unwrap().scope;
    let global = s
        .insert(NewMemory::new("deploys happen on tuesdays"))
        .unwrap();
    let mut local = NewMemory::new("alpha deploys on thursdays");
    local.project = Some("/p".into());
    local.shadows = Some(global.id.clone());
    let local = s.insert(local).unwrap();
    let in_p = |s: &Store| -> Vec<String> {
        s.list(&ListFilter {
            view: View::in_project("/p"),
            ..Default::default()
        })
        .unwrap()
        .into_iter()
        .map(|m| m.content)
        .collect()
    };
    assert!(!in_p(&s).contains(&global.content), "shadowed before");
    assert!(s.set_label(&local.id, Mode::Work).unwrap());
    assert_eq!(label(&s, &local.id).as_deref(), Some("work:me"));
    assert!(
        in_p(&s).contains(&global.content),
        "a link holds within one label"
    );
    assert!(s.set_label(&local.id, Mode::Personal).unwrap());
    assert_eq!(label(&s, &local.id), None);
    assert!(!in_p(&s).contains(&global.content), "and holds again");

    let old = s.insert(NewMemory::new("the editor is vim")).unwrap();
    s.supersede(&old.id, NewMemory::new("the editor is helix"))
        .unwrap()
        .unwrap();
    assert!(!s.set_label(&old.id, Mode::Work).unwrap(), "history stays");
    let mut pin = NewMemory::new("answer in english");
    pin.agent = RETOLD.into();
    let pin = s.insert(pin).unwrap();
    assert!(!s.set_label(&pin.id, Mode::Work).unwrap(), "rules stay");
    assert!(!s.set_label("no-such-id", Mode::Work).unwrap());

    // Made personal, a work memory gives work sessions back the work
    // memory it replaced; made work again, it gives nothing back.
    let work_view = View {
        scopes: Scopes::AnyOf(vec!["work:me".into()]),
        ..View::in_project("/p")
    };
    let in_work = |s: &Store| -> Vec<String> {
        s.list(&ListFilter {
            view: work_view.clone(),
            ..Default::default()
        })
        .unwrap()
        .into_iter()
        .map(|m| m.content)
        .collect()
    };
    let mut queue = NewMemory::new("the queue is rabbitmq");
    queue.scope = Some("work:me".into());
    let queue = s.insert(queue).unwrap();
    let mut newer = NewMemory::new("the queue is kafka");
    newer.scope = Some("work:me".into());
    let newer = s.supersede(&queue.id, newer).unwrap().unwrap();
    assert_eq!(in_work(&s), vec!["the queue is kafka".to_string()]);
    assert!(s.set_label(&newer.id, Mode::Personal).unwrap());
    assert_eq!(in_work(&s), vec!["the queue is rabbitmq".to_string()]);
    let found = s.search(
        "rabbitmq",
        &ListFilter {
            view: work_view.clone(),
            ..Default::default()
        },
    );
    assert_eq!(found.unwrap().len(), 1, "searchable again");
    assert!(s.set_label(&newer.id, Mode::Work).unwrap());
    assert_eq!(s.get(&queue.id).unwrap().unwrap().status, "active");

    // In a team install, personal is the person's own label.
    s.set_person("ana").unwrap();
    assert!(s.set_label(&local.id, Mode::Work).unwrap());
    assert_eq!(label(&s, &local.id).as_deref(), Some("work:ana"));
    assert!(s.set_label(&local.id, Mode::Personal).unwrap());
    assert_eq!(label(&s, &local.id).as_deref(), Some("person:ana"));
}

/// A caller that may be in any of several sessions reads as the
/// strictest of them and writes work only if all of them are: a personal
/// session's note never becomes work.
#[test]
fn a_caller_in_one_of_several_sessions_reads_strictest_and_writes_work_only_if_all_are() {
    let mut s = store();
    s.set_session_mode("w", Choice::Work).unwrap();
    let among = |sessions: &[&str]| Who {
        among: sessions.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    };
    let both = among(&["p", "w"]);
    assert_eq!(s.mode_of(&both).unwrap().mode, Mode::Work);
    assert_eq!(s.label_of(&both).unwrap(), None);
    assert_eq!(s.label_of(&among(&["w", "p"])).unwrap(), None);
    s.set_session_mode("w2", Choice::Work).unwrap();
    assert_eq!(
        s.label_of(&among(&["w", "w2"])).unwrap().as_deref(),
        Some("work:me"),
        "every one of them is work"
    );
    assert_eq!(
        s.mode_of(&among(&["p", "q"])).unwrap(),
        SessionMode::DEFAULT
    );
    let one = Who {
        session: Some("w".into()),
        ..Default::default()
    };
    assert_eq!(s.label_of(&one).unwrap().as_deref(), Some("work:me"));
    assert!(!s.who_discarded(&both));
    assert!(s.keeps(&both).unwrap());
    s.set_session_mode("w", Choice::Off).unwrap();
    assert!(!s.keeps(&both).unwrap(), "one of them keeps nothing");
    s.set_session_mode("w", Choice::Work).unwrap();
    s.meta_set(&format!("{DISCARDED}p"), "1").unwrap();
    assert!(s.who_discarded(&both));
    assert!(!s.keeps(&both).unwrap(), "one of them was discarded");
}

#[test]
fn naming_the_person_renames_work_memories_too() {
    let mut s = store();
    let mut n = NewMemory::new("the deploy target is k8s");
    n.scope = Some(s.work_label().unwrap());
    let id = s.insert(n).unwrap().id;
    assert_eq!(s.work_label().unwrap(), "work:me");
    s.set_person("ana").unwrap();
    assert_eq!(
        s.get(&id).unwrap().unwrap().scope.as_deref(),
        Some("work:ana")
    );
    s.set_person("bea").unwrap();
    assert_eq!(
        s.get(&id).unwrap().unwrap().scope.as_deref(),
        Some("work:bea")
    );
    assert_eq!(s.work_label().unwrap(), "work:bea");
}

/// Discarding a branch forgets what it saved and gives back what it had
/// replaced from elsewhere; its own drafts stay history.
#[test]
fn discarding_a_session_restores_what_it_replaced() {
    let mut s = store();
    let from = |content: &str, session: &str| {
        let mut n = NewMemory::new(content);
        n.session_id = Some(session.into());
        n
    };
    let trunk = s.insert(from("the database is postgres", "trunk")).unwrap();
    let kept = s.insert(from("deploys run on fridays", "trunk")).unwrap();
    // The branch changes the trunk's decision, then changes its own mind.
    let tried = s
        .supersede(&trunk.id, from("the database is sqlite", "branch"))
        .unwrap()
        .unwrap();
    let settled = s
        .supersede(
            &tried.id,
            from("the database is sqlite in WAL mode", "branch"),
        )
        .unwrap()
        .unwrap();
    // And the trunk's own older wording, read later, is filed straight
    // into that fact's history — never current, so never brought back.
    let older = s
        .record_superseded(from("the database was mysql", "trunk"), &settled.id)
        .unwrap()
        .unwrap();
    let draft = s.insert(from("try redis for the cache", "branch")).unwrap();
    s.supersede(&draft.id, from("try memcached for the cache", "branch"))
        .unwrap()
        .unwrap();
    s.insert(from("the branch renamed the crate", "branch"))
        .unwrap();

    assert_eq!(s.forget_session("branch").unwrap(), (3, 1));
    assert_eq!(s.get(&trunk.id).unwrap().unwrap().status, "active");
    assert_eq!(s.get(&kept.id).unwrap().unwrap().status, "active");
    assert_eq!(s.get(&draft.id).unwrap().unwrap().status, "superseded");
    assert_eq!(s.get(&older.id).unwrap().unwrap().status, "superseded");
    assert_eq!(hits(&s, "database"), vec!["the database is postgres"]);
    assert!(s.session_discarded("branch"));
    assert!(
        hits(&s, "cache").is_empty(),
        "a draft of the branch came back"
    );
    assert_eq!(
        s.forget_session("branch").unwrap(),
        (0, 0),
        "twice is nothing"
    );
}
