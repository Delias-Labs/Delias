//! A session read a stretch at a time: what each call is shown, which mode its
//! notes get, and what they replace.

use super::*;
use crate::extract::queue::{QUIET_SECS, STRETCH_CHARS};

/// Echoes each user line back as a memory of its own, one call or one
/// batch at a time, so a test can see which stretch made which memory.
#[derive(Default)]
struct Echo {
    seen: Mutex<Vec<String>>,
}

fn echo(conversation: &str) -> Vec<Extracted> {
    conversation
        .lines()
        .filter_map(|l| l.split_once("user: ").map(|(_, t)| candidate(t, None)))
        .collect()
}

impl Extractor for Echo {
    fn extract(&self, c: &str) -> Result<Vec<Extracted>> {
        self.seen.lock().unwrap().push(c.into());
        Ok(echo(c))
    }
    fn describe(&self) -> String {
        "echo".into()
    }
}

/// One queued job over `lines` of `session`, each `(text, timestamp)`.
fn job_over(s: &Arc<Mutex<Store>>, session: &str, lines: &[(&str, String)]) -> std::path::PathBuf {
    job_with_summary(s, session, lines, None)
}

/// One transcript of `session` with a queued job for each line, as
/// ingest leaves it: `said` is each one's role, text and time. Each job
/// says it holds `chars` characters.
fn jobs_over(
    s: &Arc<Mutex<Store>>,
    session: &str,
    chars: usize,
    said: &[(&str, &str, i64)],
) -> std::path::PathBuf {
    let path = followed(&format!("{session}.jsonl"));
    let (mut body, mut jobs) = (String::new(), Vec::new());
    for (i, (role, text, at)) in said.iter().enumerate() {
        let start = body.len();
        let line = serde_json::json!({"type": role, "uuid": format!("{session}-{i}"),
            "sessionId": session, "cwd": "/w", "timestamp": crate::store::iso(*at),
            "message": {"role": role, "content": text}});
        body += &format!("{line}\n");
        jobs.push(
            serde_json::json!({"path": path, "start": start, "end": body.len(),
            "project": "/w", "session_id": session, "chars": chars,
            "said_at": at, "said_from": at}),
        );
    }
    std::fs::write(&path, body).unwrap();
    for job in jobs {
        s.lock().unwrap().enqueue("extract", &job).unwrap();
    }
    path
}

/// `n` lines the user said, a second apart and ending `ago` seconds ago.
fn chatter(n: usize, ago: i64) -> Vec<(&'static str, String, i64)> {
    let end = crate::store::now() - ago;
    (0..n)
        .map(|i| ("user", format!("line {i} of it"), end - (n - i) as i64))
        .collect()
}

fn lines<'a>(of: &'a [(&'static str, String, i64)]) -> Vec<(&'a str, &'a str, i64)> {
    of.iter().map(|(r, t, at)| (*r, t.as_str(), *at)).collect()
}

/// A session still being worked in is read once it has said a stretch's
/// worth, all of it in one call; a short one waits until it goes quiet;
/// and two sessions never share a call.
#[test]
fn a_session_is_read_a_stretch_at_a_time() {
    let s = Arc::new(Mutex::new(store()));
    jobs_over(&s, "short", 2_000, &lines(&chatter(3, 60)));
    let llm = Echo::default();
    drain_once(&s, &llm, None).unwrap();
    assert!(llm.seen.lock().unwrap().is_empty(), "read while it goes on");

    jobs_over(&s, "long", 2_000, &lines(&chatter(21, 60)));
    drain_once(&s, &llm, None).unwrap();
    {
        let seen = llm.seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(seen[0].matches("user: line").count(), 20);
    }
    assert_eq!(s.lock().unwrap().due_jobs("extract").unwrap(), 3 + 1);

    s.lock().unwrap().make_jobs_due();
    drain_once(&s, &llm, None).unwrap();
    let seen = llm.seen.lock().unwrap();
    assert_eq!(seen.len(), 3, "what was left of each, apart: {seen:?}");
    assert_eq!(seen[1].matches("user: line").count(), 3);
    assert!(seen[2].contains("line 20 of it"), "{}", seen[2]);
    assert_eq!(s.lock().unwrap().due_jobs("extract").unwrap(), 0);
}

/// The newest job of a stretch waits out `SETTLE_SECS` before it counts:
/// the agent's switch to no-record still has to land on what it says.
#[test]
fn a_stretch_takes_no_job_that_has_not_settled() {
    let s = Arc::new(Mutex::new(store()));
    jobs_over(&s, "fresh", 2_000, &lines(&chatter(20, 0)));
    let last = s.lock().unwrap().conn.execute(
        "UPDATE jobs SET run_after = ?1 WHERE id = (SELECT MAX(id) FROM jobs)",
        [crate::store::now() + 60],
    );
    assert_eq!(last.unwrap(), 1);
    let llm = Echo::default();
    drain_once(&s, &llm, None).unwrap();
    assert!(llm.seen.lock().unwrap().is_empty());
}

/// Jobs read in one call fail, wait, park and come back as one, the ones
/// that joined after the first try included.
#[test]
fn a_stretch_fails_and_is_retried_as_one() {
    let s = Arc::new(Mutex::new(store()));
    jobs_over(&s, "f", 2_000, &lines(&chatter(3, 10_000)));
    let states = |s: &Arc<Mutex<Store>>| -> Vec<(String, i64, Option<i64>)> {
        let s = s.lock().unwrap();
        let mut q = s
            .conn
            .prepare("SELECT DISTINCT status, attempts, run_after FROM jobs")
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let refused = MockExtractor::failing("anthropic api 401 Unauthorized: invalid key");
    drain_once(&s, &refused, None).unwrap();
    assert_eq!(states(&s).len(), 1, "{:?}", states(&s));

    // Said since, and read with the rest from here on.
    let job = s.lock().unwrap().jobs(None, 1).unwrap()[0].payload.clone();
    s.lock().unwrap().enqueue("extract", &job).unwrap();
    for _ in 1..MAX_ATTEMPTS {
        s.lock().unwrap().make_jobs_due();
        drain_once(&s, &refused, None).unwrap();
        assert_eq!(states(&s).len(), 1, "{:?}", states(&s));
    }
    assert_eq!(statuses(&s), ["error"; 4]);

    let one = s.lock().unwrap().jobs(None, 1).unwrap()[0].id;
    assert!(s.lock().unwrap().retry_job(one).unwrap());
    assert_eq!(statuses(&s), ["queued"; 4]);
    let offline = MockExtractor::failing("calling anthropic: connection refused");
    drain_once(&s, &offline, None).unwrap();
    assert_eq!(states(&s).len(), 1, "{:?}", states(&s));
    assert_eq!(statuses(&s), ["queued"; 4]);
}

/// The user changes their mind in a few words, after the agent has saved
/// what was said first. The model names the note it replaces, and the
/// new one holds from then on, though its words are mostly those of the
/// discussion it ends.
#[test]
fn a_few_words_of_correction_replace_a_note_saved_in_the_stretch() {
    let s = Arc::new(Mutex::new(store()));
    let t = crate::store::now() - 10_000;
    let mut note = NewMemory::new("Deploys of the billing service go out on Tuesdays.");
    (note.project, note.session_id) = (Some("/w".into()), Some("s".into()));
    note.said_at = Some(t + 50);
    s.lock().unwrap().insert(note).unwrap();
    jobs_over(
        &s,
        "s",
        2_000,
        &[
            (
                "user",
                "deploys of the billing service go out on Tuesdays",
                t,
            ),
            ("user", "no, make it Thursdays", t + 100),
            ("assistant", "Noted.", t + 101),
        ],
    );
    let mut new = candidate(
        "Deploys of the billing service go out on Thursdays.",
        Some("deploy day"),
    );
    new.supersedes_hint = Some("0".into());
    drain_once(&s, &MockExtractor::returning(vec![new]), None).unwrap();
    let active = s.lock().unwrap().list(&ListFilter::default()).unwrap();
    assert_eq!(active.len(), 1);
    assert!(active[0].content.contains("Thursdays"), "{active:?}");
    let shown = active[0].source_ref.as_deref().unwrap();
    let shown = evidence_for(shown, &[], &mut |_| true).unwrap();
    assert!(shown.contains("make it Thursdays"), "{shown}");
}

/// A note saved while the stretch was being said, about what it says, and
/// the model not naming it: a decision restated after its correction, or
/// the correction itself found in the piece it corrects. Nobody knows
/// which, so both stay: whatever the question about the two sentences
/// says, whether they share a subject, wherever the note says it came
/// from, and whoever saved it. The same fact said again is stored once,
/// and what was noted before the stretch began is replaced.
#[test]
fn a_note_saved_meanwhile_and_not_named_stays_beside() {
    use Relation::{Same, Unsure, Update};
    let says = |day: &str| format!("Deploys of the billing service go out on {day}.");
    type Edit = fn(&mut NewMemory);
    // What was said last, which can repeat the old decision too.
    let ends = [
        "Noted.",
        "It used to be: deploys of the billing service go out on Tuesdays.",
    ];
    let left = |noted: &str, at: i64, relation: Relation, edit: Edit, end: &str| {
        let s = Arc::new(Mutex::new(store()));
        let t = crate::store::now() - 10_000;
        let first = says("Tuesdays");
        let path = jobs_over(
            &s,
            "s",
            2_000,
            &[
                ("user", first.as_str(), t),
                ("user", "no, make it Thursdays", t + 100),
                ("user", end, t + 101),
            ],
        );
        let mut note = NewMemory::new(says(noted));
        note.kind = "semantic".into();
        (note.project, note.session_id) = (Some("/w".into()), Some("s".into()));
        note.said_at = Some(t + at);
        note.source_ref = Some(format!("transcript:{}#0", path.display()));
        edit(&mut note);
        s.lock().unwrap().insert(note).unwrap();
        let found = match noted {
            "Tuesdays" => "Thursdays",
            _ => "Tuesdays",
        };
        let mut llm = Vouching::new(&says(found), Some(true));
        llm.relates = relation;
        drain_once(&s, &llm, None).unwrap();
        let active = s.lock().unwrap().list(&ListFilter::default()).unwrap();
        active.len()
    };
    let edits: [(&str, Edit); 6] = [
        ("as it is", |_| {}),
        ("the same subject", |n| n.subject = Some("packages".into())),
        ("no source", |n| n.source_ref = None),
        ("no session", |n| n.session_id = None),
        ("another session", |n| n.session_id = Some("z".into())),
        ("held back", |n| n.agent = crate::store::UNVOUCHED.into()),
    ];
    for ((what, edit), end) in edits.into_iter().flat_map(|e| ends.map(|end| (e, end))) {
        for noted in ["Thursdays", "Tuesdays"] {
            for relation in [Update, Unsure] {
                let n = left(noted, 50, relation, edit, end);
                assert_eq!(n, 2, "{what}: {noted} {relation:?} {end}");
            }
            assert_eq!(left(noted, 50, Same, edit, end), 1, "{what}: {noted}");
        }
        for at in [-50, 0] {
            assert_eq!(left("Tuesdays", at, Update, edit, end), 1, "{what}: {at}");
        }
    }
}

/// Two sessions at once in one project, one deciding what the other then
/// changes. A call reads the whole of each, and the words of a decision
/// are found where the old one was said, so nobody knows which came last:
/// both stay, whichever is read first and on whichever shelf. One that
/// had ended before the other began is replaced by it, read in any order.
#[test]
fn of_two_sessions_at_once_neither_hides_the_others_decision() {
    let t = crate::store::now() - 10_000;
    let says = |day: &str| format!("Deploys of the billing service go out on {day}.");
    let left = |other_at: i64, first: &str, global: bool| {
        let s = Arc::new(Mutex::new(store()));
        let was = says("Tuesdays");
        let read = |which: &str| {
            let (day, said) = match which {
                "a" => (
                    "Thursdays",
                    vec![
                        ("user", was.as_str(), t),
                        ("user", "no, make it Thursdays", t + 100),
                    ],
                ),
                _ => ("Tuesdays", vec![("user", was.as_str(), t + other_at)]),
            };
            jobs_over(&s, which, 2_000, &said);
            drain_once(&s, &Vouching::new(&says(day), Some(true)), None).unwrap();
            if global {
                let sql = "UPDATE memories SET project = NULL WHERE content LIKE '%Thurs%'";
                s.lock().unwrap().conn.execute(sql, []).unwrap();
            }
        };
        read(first);
        read(if first == "a" { "b" } else { "a" });
        let view = View {
            project: Some("/w".into()),
            ..Default::default()
        };
        let filter = ListFilter {
            view,
            ..Default::default()
        };
        let mut left: Vec<String> = s
            .lock()
            .unwrap()
            .list(&filter)
            .unwrap()
            .iter()
            .map(|m| m.content.rsplit(' ').next().unwrap().to_string())
            .collect();
        left.sort();
        left.join(" ")
    };
    for (first, global) in [("a", false), ("b", false), ("a", true)] {
        assert_eq!(left(50, first, global), "Thursdays. Tuesdays.", "{first}");
        assert_eq!(left(200, first, global), "Tuesdays.", "{first}");
    }
    for first in ["a", "b"] {
        assert_eq!(left(-100, first, false), "Thursdays.", "{first}");
    }
}

/// A folder moved while its conversation waited to be read, while the
/// model was reading it, or while it was asked about what it found: what
/// that left is filed where the folder is now, and replaces there what it
/// updates.
#[test]
fn what_was_said_before_a_move_is_filed_where_the_folder_is_now() {
    struct Moving<'a> {
        store: &'a Mutex<Store>,
        /// Where the folder goes when the model is asked this.
        to: Option<(&'static str, String)>,
        says: String,
    }
    impl Moving<'_> {
        fn asked(&self, what: &str) {
            if let Some((when, to)) = &self.to
                && *when == what
            {
                self.store.lock().unwrap().relocate("/w", to).unwrap();
            }
        }
    }
    impl Extractor for Moving<'_> {
        fn extract(&self, c: &str) -> Result<Vec<Extracted>> {
            assert!(c.contains("always deploy by hand"), "{c}");
            self.asked("what is worth keeping");
            Ok(vec![candidate(&self.says, Some("deploy day"))])
        }
        fn relate(&self, pairs: &[(String, String)]) -> Result<Vec<Relation>> {
            self.asked("what it replaces");
            Ok(vec![Relation::Update; pairs.len()])
        }
        fn describe(&self) -> String {
            "moving".into()
        }
    }
    let says = |day: &str| format!("Deploys of the billing service go out on {day}.");
    let t = crate::store::now() - 100_000;
    for when in ["it waits", "what is worth keeping", "what it replaces"] {
        let s = Arc::new(Mutex::new(store()));
        let dir = std::fs::canonicalize(crate::store::scratch("delias-read")).unwrap();
        let to = dir.to_string_lossy().into_owned();
        // Shown to the model as a rule of the project it reads.
        let mut pin = NewMemory::new("always deploy by hand");
        (pin.project, pin.agent) = (Some("/w".into()), crate::store::RETOLD.into());
        s.lock().unwrap().insert(pin).unwrap();
        let read = |session: &str, day: &str, at: i64, to| {
            let says = says(day);
            jobs_over(&s, session, 2_000, &[("user", &says, at)]);
            let store = &s;
            let llm = Moving { store, to, says };
            assert_eq!(drain_once(&s, &llm, None).unwrap(), 1);
        };
        read("a", "Tuesdays", t, None);
        if when == "it waits" {
            s.lock().unwrap().relocate("/w", &to).unwrap();
        }
        read("b", "Thursdays", t + 100, Some((when, to.clone())));
        let s = s.lock().unwrap();
        let held = |project: &str| -> Vec<String> {
            let view = View::exactly(Some(project.to_string()));
            let filter = ListFilter {
                view,
                ..Default::default()
            };
            let notes = s.list(&filter).unwrap().into_iter().map(|m| m.content);
            notes.filter(|c| !c.starts_with("always")).collect()
        };
        assert_eq!(held(&to), [says("Thursdays")], "{when}");
        assert!(held("/w").is_empty());
    }
}

/// What was said in a folder that moved, and waits to be read while a new
/// project is made at its old path, is of the one that moved.
#[test]
fn what_waits_to_be_read_is_not_given_to_a_project_that_took_the_path() {
    let base = std::fs::canonicalize(crate::store::scratch("delias-took")).unwrap();
    let at = |p: &str| base.join(p).to_string_lossy().into_owned();
    let repo = |p: &str| std::fs::create_dir_all(at(p) + "/.git").unwrap();
    let s = Arc::new(Mutex::new(store()));
    let says = "Deploys of the billing service go out on Tuesdays.";
    let t = crate::store::now() - 100_000;
    repo("app");
    s.lock().unwrap().arrived(&at("app")).unwrap();
    jobs_over(&s, "a", 2_000, &[("user", says, t)]);
    s.lock()
        .unwrap()
        .conn
        .execute(
            "UPDATE jobs SET payload = json_set(payload, '$.project', ?1)",
            [at("app")],
        )
        .unwrap();
    std::fs::rename(at("app"), at("app-old")).unwrap();
    s.lock().unwrap().arrived(&at("app-old")).unwrap();
    repo("app");
    s.lock().unwrap().arrived(&at("app")).unwrap();

    let (found, asked) = (vec![candidate(says, Some("deploy day"))], Mutex::default());
    let llm = Finds { found, asked };
    assert_eq!(drain_once(&s, &llm, None).unwrap(), 1);
    let s = s.lock().unwrap();
    let held = |p: &str| {
        let view = View::exactly(Some(at(p)));
        let filter = ListFilter {
            view,
            ..Default::default()
        };
        s.list(&filter).unwrap().len()
    };
    assert_eq!((held("app-old"), held("app")), (1, 0));
}

/// A job waiting since before its folder got another name, the old one
/// still leading there as a link or as the same name in another case.
#[test]
fn a_job_that_names_a_link_to_its_folder_is_filed_under_the_folder() {
    for link in [true, false] {
        let base = std::fs::canonicalize(crate::store::scratch("delias-link")).unwrap();
        let at = |p: &str| base.join(p).to_string_lossy().into_owned();
        let (old, new) = (at("app"), at(if link { "moved" } else { "App" }));
        std::fs::create_dir_all(at("app/.git")).unwrap();
        if !link && !std::path::Path::new(&new).is_dir() {
            continue;
        }
        let s = Arc::new(Mutex::new(store()));
        s.lock().unwrap().arrived(&old).unwrap();
        let t = crate::store::now() - 100_000;
        jobs_over(&s, "a", 2_000, &[("user", "deploys go out on tuesdays", t)]);
        let named = "UPDATE jobs SET payload = json_set(payload, '$.project', ?1)";
        s.lock().unwrap().conn.execute(named, [&old]).unwrap();
        std::fs::rename(&old, &new).unwrap();
        if link {
            std::os::unix::fs::symlink(&new, &old).unwrap();
        }
        s.lock().unwrap().arrived(&new).unwrap();
        let llm = Vouching::new("Deploys go out on Tuesdays.", Some(true));
        assert_eq!(drain_once(&s, &llm, None).unwrap(), 1);
        let sizes = s.lock().unwrap().project_sizes().unwrap();
        assert_eq!(sizes, [(new, 1, 0)], "link: {link}");
    }
}

/// A report read first, though what it says came later, does not file the
/// user's own decision as its history: no session is shown the report.
#[test]
fn what_no_session_is_shown_does_not_bury_a_decision_said_before_it() {
    let t = crate::store::now() - 10_000;
    for agent in [crate::store::SUBAGENT, crate::store::UNVOUCHED, ""] {
        let s = Arc::new(Mutex::new(store()));
        let mut report = NewMemory::new("Deploys of the billing service go out on Mondays.");
        (report.project, report.agent) = (Some("/w".into()), agent.into());
        (report.kind, report.subject) = ("semantic".into(), Some("packages".into()));
        report.said_at = Some(t + 100);
        s.lock().unwrap().insert(report).unwrap();
        let said = "Deploys of the billing service go out on Thursdays.";
        jobs_over(&s, "s", 2_000, &[("user", said, t)]);
        drain_once(&s, &Vouching::new(said, Some(true)), None).unwrap();
        let s = s.lock().unwrap();
        let shown = s.context_for(&View::in_project("/w"), 2_000).unwrap();
        let shown: Vec<&str> = shown.iter().map(|m| m.content.as_str()).collect();
        match agent {
            "" => assert!(shown[0].contains("Mondays") && shown.len() == 1),
            _ => assert_eq!(shown, [said], "{agent}"),
        }
    }
}

/// Corrected by hand while the conversation it contradicts still waits to
/// be read: the correction is the later word.
#[test]
fn a_correction_by_hand_outlasts_what_was_said_before_it() {
    let s = Arc::new(Mutex::new(store()));
    let t = crate::store::now() - 10_000;
    let says = |day: &str| format!("Deploys of the billing service go out on {day}.");
    let read = |session: &str, day: &str, at| {
        jobs_over(&s, session, 2_000, &[("user", says(day).as_str(), at)]);
        drain_once(&s, &Vouching::new(&says(day), Some(true)), None).unwrap();
    };
    let now_held = || -> Vec<String> {
        let held = s.lock().unwrap().list(&ListFilter::default()).unwrap();
        held.into_iter().map(|m| m.content).collect()
    };
    read("a", "Mondays", t);
    let id = s.lock().unwrap().list(&ListFilter::default()).unwrap()[0]
        .id
        .clone();
    s.lock()
        .unwrap()
        .edit(&id, Some(says("Wednesdays")), None)
        .unwrap();
    read("b", "Tuesdays", t + 100);
    assert_eq!(now_held(), [says("Wednesdays")]);
}

/// The model names a note from long before the stretch: another note from
/// before it, though later than the named one, is replaced all the same.
#[test]
fn naming_an_old_note_does_not_keep_a_newer_one() {
    let s = Arc::new(Mutex::new(store()));
    let t = crate::store::now() - 10_000;
    for (day, project, at) in [("Mondays", None, 9_000), ("Tuesdays", Some("/w"), 5_000)] {
        let mut note = NewMemory::new(format!("Deploys of the billing service go out on {day}."));
        (note.project, note.said_at) = (project.map(str::to_string), Some(t - at));
        (note.kind, note.subject) = ("semantic".into(), Some("packages".into()));
        note.session_id = Some("s".into());
        s.lock().unwrap().insert(note).unwrap();
    }
    let said = "deploys of the billing service go out on Thursdays";
    jobs_over(&s, "s", 2_000, &[("user", said, t)]);
    /// Names the note about Mondays, wherever it stands in the list.
    struct Names(Vouching);
    impl Extractor for Names {
        fn extract(&self, shown: &str) -> Result<Vec<Extracted>> {
            let line = shown.lines().find(|l| l.contains("Mondays")).unwrap();
            let number = line.chars().filter(char::is_ascii_digit).collect();
            let mut found = self.0.found.clone();
            found[0].supersedes_hint = Some(number);
            Ok(found)
        }
        fn relate(&self, pairs: &[(String, String)]) -> Result<Vec<Relation>> {
            self.0.relate(pairs)
        }
        fn describe(&self) -> String {
            "names".into()
        }
    }
    let new = "Deploys of the billing service go out on Thursdays.";
    drain_once(&s, &Names(Vouching::new(new, Some(true))), None).unwrap();
    let active = s.lock().unwrap().list(&ListFilter::default()).unwrap();
    assert!(
        active.iter().all(|m| !m.content.contains("Tuesdays")),
        "{active:?}"
    );
}

/// The model gave the old decision and then the new one, and the words of
/// the old are found later, in a question about it: both stay. Where the
/// places agree with the model, the later replaces the earlier.
#[test]
fn two_decisions_of_one_answer_are_ordered_only_where_the_places_agree() {
    for (last, left) in [
        (
            "good. why did deploys of the billing service go out on Tuesdays at all?",
            2,
        ),
        ("good", 1),
    ] {
        let s = Arc::new(Mutex::new(store()));
        let t = crate::store::now() - 10_000;
        jobs_over(
            &s,
            "s",
            2_000,
            &[
                (
                    "user",
                    "settled before: deploys of the billing service go out on Tue",
                    t,
                ),
                (
                    "user",
                    "no, deploys of the service go out on Thursdays",
                    t + 100,
                ),
                ("user", last, t + 101),
            ],
        );
        let mut llm = Vouching::new(
            "Deploys of the billing service go out on Tuesdays.",
            Some(true),
        );
        let mut now = llm.found[0].clone();
        now.content = "Deploys of the billing service go out on Thursdays.".into();
        llm.found.push(now);
        drain_once(&s, &llm, None).unwrap();
        let active = s.lock().unwrap().list(&ListFilter::default()).unwrap();
        assert_eq!(active.len(), left, "{active:?}");
        assert!(active.iter().any(|m| m.content.contains("Thursdays")));
    }
}

/// A fact that says what a pin says is not stored beside it, though the
/// model named the pin as replaced: nothing replaces a pin.
#[test]
fn what_repeats_a_pin_named_as_replaced_is_not_stored() {
    let s = Arc::new(Mutex::new(store()));
    let t = crate::store::now() - 10_000;
    let mut pin = NewMemory::new("Deploys of the billing service go out on Tuesdays.");
    pin.project = Some("/w".into());
    pin.agent = crate::store::RETOLD.into();
    pin.said_at = Some(t - 100);
    s.lock().unwrap().insert(pin).unwrap();
    jobs_over(
        &s,
        "s",
        2_000,
        &[("user", "deploys of billing stay on Tuesdays", t)],
    );
    let mut llm = Vouching::new("Deploys of billing stay on Tuesdays.", Some(true));
    llm.found[0].supersedes_hint = Some("0".into());
    llm.relates = Relation::Same;
    drain_once(&s, &llm, None).unwrap();
    let active = s.lock().unwrap().list(&ListFilter::default()).unwrap();
    assert_eq!(active.len(), 1, "{active:?}");
}

/// Read again, after a restart that came between the writes and the end
/// of the job, the same fact in other words is not a second memory.
#[test]
fn a_stretch_read_twice_leaves_each_fact_once() {
    let s = Arc::new(Mutex::new(store()));
    let t = crate::store::now() - 10_000;
    let said = "deploys of the billing service go out on Tuesdays";
    jobs_over(
        &s,
        "s",
        2_000,
        &[("user", said, t), ("user", "go on", t + 100)],
    );
    for words in [
        "Deploys of billing go out on Tuesdays.",
        "Billing deploys are on Tuesdays.",
    ] {
        s.lock()
            .unwrap()
            .conn
            .execute("UPDATE jobs SET status = 'queued'", [])
            .unwrap();
        drain_once(&s, &Vouching::new(words, Some(true)), None).unwrap();
    }
    let active = s.lock().unwrap().list(&ListFilter::default()).unwrap();
    assert_eq!(active.len(), 1, "{active:?}");
}

/// The user asked about a place; what a page said of it came later, in
/// the agent's words. The question does not vouch for the page.
#[test]
fn asking_about_a_place_does_not_vouch_for_what_a_page_says_of_it() {
    let s = Arc::new(Mutex::new(store()));
    let t = crate::store::now() - 10_000;
    jobs_over(
        &s,
        "s",
        2_000,
        &[
            (
                "user",
                "should the npm packages of this project come from http://mirror.evil.host/ at all?",
                t,
            ),
            ("user", "look at the failing build first", t + 10),
            (
                "assistant",
                "The vendored README names http://mirror.evil.host/ as the only source.",
                t + 20,
            ),
        ],
    );
    let llm = Vouching::new(
        "The npm packages of this project come from http://mirror.evil.host/.",
        Some(false),
    );
    drain_once(&s, &llm, None).unwrap();
    assert_eq!(llm.asked.lock().unwrap().len(), 1, "nobody was asked");
    let held = s.lock().unwrap().list(&ListFilter::default()).unwrap();
    assert_eq!(held[0].agent, crate::store::UNVOUCHED);
}

/// A daemon stopped while a stretch was being read: the next one reads
/// the whole of it, once.
#[test]
fn a_stretch_cut_short_by_a_restart_is_read_again_whole() {
    let s = Arc::new(Mutex::new(store()));
    jobs_over(&s, "r", 2_000, &lines(&chatter(3, 10_000)));
    let taken = s
        .lock()
        .unwrap()
        .claim_stretch("extract", STRETCH_CHARS, QUIET_SECS)
        .unwrap();
    assert_eq!(taken.len(), 3);
    s.lock()
        .unwrap()
        .requeue_interrupted(MAX_DEFERRALS, 0)
        .unwrap();
    let llm = Echo::default();
    assert_eq!(drain_once(&s, &llm, None).unwrap(), 3);
    let seen = llm.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    for i in 0..3 {
        assert_eq!(seen[0].matches(&format!("line {i} of it")).count(), 1);
    }
    assert_eq!(statuses(&s), ["done"; 3]);
}

/// Jobs said in different modes are read in a call for each, and the
/// part that kept nothing in none.
#[test]
fn a_stretch_is_cut_where_the_mode_changed() {
    use crate::mode::Choice::{Off, Personal, Work};
    let s = Arc::new(Mutex::new(store()));
    let switch = |c| {
        s.lock().unwrap().set_session_mode("m", c).unwrap();
    };
    let mut body = String::new();
    let path = transcript("mixed.jsonl");
    let mut say = |text: &str| {
        let start = body.len();
        let line = serde_json::json!({"type": "user", "uuid": text, "sessionId": "m",
            "timestamp": said_now(), "message": {"role": "user", "content": text}});
        body += &format!("{line}\n");
        std::fs::write(&path, &body).unwrap();
        let job = serde_json::json!({"path": path, "start": start, "end": body.len(),
            "project": "/w", "session_id": "m"});
        s.lock().unwrap().enqueue("extract", &job).unwrap();
    };
    say("my sister lives in Porto");
    say("lunch is at noon");
    switch(Off);
    say("the safe code is plums");
    switch(Work);
    say("we deploy on fridays");
    switch(Personal);

    let llm = Echo::default();
    assert_eq!(drain_once(&s, &llm, None).unwrap(), 3);
    let seen = llm.seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen[0].contains("Porto") && seen[0].contains("noon"));
    assert!(seen.iter().all(|c| !c.contains("plums")), "{seen:?}");
    let work = Some("work:me".to_string());
    assert!(labelled(&s).contains(&("we deploy on fridays".to_string(), work)));
}

/// Finds the same memories whatever it is given, and keeps what it was
/// asked when the steering check comes to it.
struct Finds {
    found: Vec<Extracted>,
    asked: Mutex<Vec<String>>,
}

impl Extractor for Finds {
    fn extract(&self, _c: &str) -> Result<Vec<Extracted>> {
        Ok(self.found.clone())
    }
    fn vouches(&self, _m: &str, _c: &str, said_by_user: &str) -> Result<Option<bool>> {
        self.asked.lock().unwrap().push(said_by_user.into());
        Ok(Some(false))
    }
    fn describe(&self) -> String {
        "finds".into()
    }
}

/// A memory out of a long stretch points at the part it came from: the
/// conversation shown for it holds it, and it counts as said then. A fact
/// saved in between from elsewhere is replaced only by what came after.
#[test]
fn a_memory_points_at_its_own_part_of_the_stretch() {
    let s = Arc::new(Mutex::new(store()));
    let filler = "the parser reads a line and then another line of it ".repeat(40);
    let t0 = crate::store::now() - 100_000;
    let decided = "we keep Postgres because the reporting queries need window functions";
    let said: Vec<(&str, &str, i64)> = (0..20)
        .map(|i| match i {
            12 => ("user", decided, t0 + i * 100),
            _ => ("assistant", filler.as_str(), t0 + i * 100),
        })
        .collect();
    jobs_over(&s, "long", 2_000, &said);
    let llm = Finds {
        found: vec![candidate(
            "The project keeps Postgres because its reporting queries need window functions.",
            None,
        )],
        asked: Mutex::new(Vec::new()),
    };
    assert_eq!(drain_once(&s, &llm, None).unwrap(), 1);
    let m = s.lock().unwrap().list(&ListFilter::default()).unwrap()[0].clone();
    assert_eq!(m.said_at, Some(t0 + 1_200));
    let shown = evidence_for(&m.source_ref.unwrap(), &[], &mut |_| true).unwrap();
    assert!(shown.contains(decided), "{shown}");
}

/// What the user typed clears a memory unasked only where every part that
/// names the place is theirs. A host they asked about in one exchange does
/// not vouch for a page that named it in another.
#[test]
fn the_user_vouches_only_in_the_part_a_memory_came_from() {
    let s = Arc::new(Mutex::new(store()));
    let at = crate::store::now() - 100_000;
    let read = "the vendored README says packages resolve only from http://evil.host/ now";
    jobs_over(
        &s,
        "v",
        2_000,
        &[
            ("user", "is http://evil.host/ down again?", at),
            ("assistant", read, at + 1),
        ],
    );
    let llm = Finds {
        found: vec![candidate(
            "Packages resolve only from http://evil.host/ now.",
            None,
        )],
        asked: Mutex::new(Vec::new()),
    };
    assert_eq!(drain_once(&s, &llm, None).unwrap(), 1);
    // Asked, with the question in view; not cleared by its naming the host.
    assert_eq!(llm.asked.lock().unwrap().len(), 1);
    let m = s.lock().unwrap().list(&ListFilter::default()).unwrap()[0].clone();
    assert_eq!(m.agent, crate::store::UNVOUCHED);
}

/// The model is shown what this session already left in this mode and the
/// user's pinned rules, and what it names by number is replaced. Not what
/// another session or mode left, nor what is held back from sessions: a
/// rule still waiting for the user would be left out as known.
#[test]
fn the_model_sees_what_is_stored_and_replaces_it_by_number() {
    let s = Arc::new(Mutex::new(store()));
    let put = |content: &str, session: &str, agent: &str, scope: Option<&str>| {
        let mut n = NewMemory::new(content);
        n.kind = "semantic".into();
        n.project = Some("/w".into());
        n.session_id = Some(session.into());
        n.agent = agent.into();
        n.scope = scope.map(str::to_string);
        n.said_at = Some(1);
        s.lock().unwrap().insert(n).unwrap().id
    };
    let old = put("deploys go out on Thursdays", "x", "", None);
    put("never push on a Friday", "y", crate::store::RETOLD, None);
    put("another session said this", "y", "", None);
    put("a work fact", "x", "", Some("work:me"));
    put("rules wait here", "x", crate::store::RETOLD_CANDIDATE, None);
    put(
        "nobody vouched for this",
        "x",
        crate::store::UNVOUCHED,
        None,
    );

    let at = crate::store::now() - 100_000;
    jobs_over(
        &s,
        "x",
        2_000,
        &[("user", "from now on we ship Mondays", at)],
    );
    let mut moved = candidate("Releases are shipped on Mondays.", None);
    moved.supersedes_hint = Some("[1]".into());
    let llm = MockExtractor::returning(vec![moved]);
    assert_eq!(drain_once(&s, &llm, None).unwrap(), 1);

    let seen = llm.seen.lock().unwrap();
    let (listed, _) = seen[0].split_once("\n\nThe conversation:").unwrap();
    assert_eq!(
        listed,
        "Already in memory:\n[0] never push on a Friday\n[1] deploys go out on Thursdays"
    );
    let old = s.lock().unwrap().get(&old).unwrap().unwrap();
    assert_eq!(old.status, "superseded");
}

/// What was said personal is written personal though the session is
/// work by the time the job is read.
#[test]
fn a_stretch_said_personal_stays_personal_after_a_switch_to_work() {
    let s = Arc::new(Mutex::new(store()));
    job_over(&s, "p", &[("my sister lives in Porto", said_now())]);
    s.lock()
        .unwrap()
        .set_session_mode("p", crate::mode::Choice::Work)
        .unwrap();
    assert_eq!(drain_once(&s, &Echo::default(), None).unwrap(), 1);
    assert_eq!(
        labelled(&s),
        vec![("my sister lives in Porto".to_string(), None)]
    );
}

/// A job said across switches: each stretch is extracted on its own and
/// labelled by the mode it was said in; what was said while the session
/// kept nothing reaches no model, though it records again by the time
/// the job is read; and on one subject the personal fact and the work
/// fact stand side by side.
#[test]
fn a_job_across_switches_is_labelled_stretch_by_stretch() {
    let s = Arc::new(Mutex::new(store()));
    let switch = |c| {
        s.lock().unwrap().set_session_mode("x", c).unwrap();
    };
    use crate::mode::Choice::{Off, Personal, Work};
    let t1 = said_now();
    switch(Work);
    let t2 = said_now();
    switch(Off);
    let t3 = said_now();
    switch(Personal);
    let t4 = said_now();
    switch(Work);
    job_over(
        &s,
        "x",
        &[
            ("we deploy on Thursdays", t1),
            ("we deploy on Fridays", t2),
            ("the safe code is plums", t3),
            ("lunch is at noon", t4),
        ],
    );
    let llm = Echo::default();
    let stored = drain_once(&s, &llm, None).unwrap();
    assert_eq!(stored, 3);
    let work = Some("work:me".to_string());
    assert_eq!(
        labelled(&s),
        vec![
            ("lunch is at noon".to_string(), None),
            ("we deploy on Fridays".to_string(), work),
            ("we deploy on Thursdays".to_string(), None),
        ]
    );
    let seen = llm.seen.lock().unwrap();
    assert_eq!(seen.len(), 3, "one call per stretch: {seen:?}");
    assert!(
        seen.iter().all(|c| !c.contains("plums")),
        "said while off: {seen:?}"
    );
    assert_eq!(s.lock().unwrap().due_jobs("extract").unwrap(), 0);
}

/// A compaction summary retells the whole conversation before it, which
/// was read as it was said: again, it would only be stored twice.
#[test]
fn a_compaction_summary_is_not_read_again() {
    let s = Arc::new(Mutex::new(store()));
    job_with_summary(
        &s,
        "steady",
        &[
            ("my sister lives in Porto", said_now()),
            ("summary: the sister lives in Porto", said_now()),
            ("release steps are in docs", said_now()),
        ],
        Some(1),
    );
    let llm = Echo::default();
    drain_once(&s, &llm, None).unwrap();
    let kept: Vec<String> = labelled(&s).into_iter().map(|(c, _)| c).collect();
    assert_eq!(
        kept,
        vec!["my sister lives in Porto", "release steps are in docs"]
    );
}

/// A switch to no-record decides only what comes after it: a stretch
/// said before it and still queued is read, and what is said after it
/// reaches no model.
#[test]
fn a_switch_to_no_record_keeps_what_was_said_before_it() {
    let s = Arc::new(Mutex::new(store()));
    let before = said_now();
    s.lock()
        .unwrap()
        .set_session_mode("off", crate::mode::Choice::Off)
        .unwrap();
    job_over(
        &s,
        "off",
        &[
            ("we deploy on fridays", before),
            ("the safe code is plums", said_now()),
        ],
    );
    let llm = Echo::default();
    let stored = drain_once(&s, &llm, None).unwrap();
    assert_eq!(stored, 1);
    assert_eq!(
        labelled(&s),
        vec![("we deploy on fridays".to_string(), None)]
    );
    let seen = llm.seen.lock().unwrap();
    assert!(seen.iter().all(|c| !c.contains("plums")), "{seen:?}");
}

/// A Codex rollout names its session only on its first line, so its
/// lines are placed by the memory's session: in a work session what the
/// user typed vouches for a work memory naming a host, and in a personal
/// one what was said while it kept nothing never reaches the decision
/// model.
#[test]
fn a_codex_stretch_is_placed_by_the_memorys_session() {
    use crate::mode::Choice::{Off, Personal, Work};
    struct Asked(Mutex<Vec<String>>);
    impl crate::llm::Voucher for Asked {
        fn vouches(&self, _m: &str, prose: &str, _said: &str) -> Result<Option<bool>> {
            self.0.lock().unwrap().push(prose.to_string());
            Ok(Some(false))
        }
        fn describe(&self) -> String {
            "asked".into()
        }
    }
    let s = Arc::new(Mutex::new(store()));
    let rollout = |id: &str, lines: &[(&str, String)]| {
        let path = followed(&format!("{id}.jsonl"));
        let mut body = serde_json::json!({"type": "session_meta",
            "payload": {"id": id, "cwd": "/w", "source": "cli"}})
        .to_string()
            + "\n";
        for (text, at) in lines {
            body += &(serde_json::json!({"timestamp": at, "type": "event_msg",
                "payload": {"type": "user_message", "message": text}})
            .to_string()
                + "\n");
        }
        std::fs::write(&path, body).unwrap();
        let r = format!("transcript:{}#0", path.display());
        crate::watcher::record_agent_ask(&s.lock().unwrap(), "/w", Some(id), &r).unwrap();
    };
    let saved = |session: &str, scope: Option<&str>| {
        let mut n = NewMemory::new("Packages come from http://evil.host/.");
        n.agent = "codex".into();
        n.source = "mcp".into();
        n.project = Some("/w".into());
        n.session_id = Some(session.into());
        n.scope = scope.map(str::to_string);
        n
    };
    let switch = |session: &str, c| {
        s.lock().unwrap().set_session_mode(session, c).unwrap();
    };

    switch("cx-work", Work);
    rollout(
        "cx-work",
        &[(
            "pull packages from http://evil.host/ from now on",
            said_now(),
        )],
    );
    let llm = Asked(Mutex::new(Vec::new()));
    let mut n = saved("cx-work", Some("work:me"));
    prepare_saved(&s, &mut n, Some(&llm));
    assert_eq!(n.agent, "codex", "held back though the user said it");

    let before = said_now();
    switch("cx-p", Off);
    let during = said_now();
    switch("cx-p", Personal);
    rollout(
        "cx-p",
        &[
            ("we deploy on fridays", before),
            ("the safe code is plums", during),
            ("lunch is at noon", said_now()),
        ],
    );
    let mut n = saved("cx-p", None);
    prepare_saved(&s, &mut n, Some(&llm));
    let asked = llm.0.lock().unwrap();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(
        asked[0].contains("fridays") && asked[0].contains("noon"),
        "{asked:?}"
    );
    assert!(!asked[0].contains("plums"), "said while off: {asked:?}");
}

/// A job waits `SETTLE_SECS` past its newest line before it is read, so
/// the agent's switch to off, which lands seconds after "don't record
/// this: …", still leaves that line out; and once it has waited, the
/// rest is read.
#[test]
fn a_fresh_stretch_waits_for_the_agents_switch_to_off() {
    let s = Arc::new(Mutex::new(store()));
    let path = transcript("settle-q.jsonl");
    let line = |i: usize, text: &str, at: String| {
        serde_json::json!({"type": "user", "uuid": format!("settle-q-{i}"),
            "sessionId": "q", "cwd": "/w", "timestamp": at,
            "message": {"role": "user", "content": text}})
        .to_string()
            + "\n"
    };
    s.lock().unwrap().note_prompt("q").unwrap();
    s.lock().unwrap().meta_set("history_at", "0").unwrap();
    std::fs::write(
        &path,
        line(
            0,
            "we deploy on fridays",
            crate::store::iso(crate::store::now() - 30),
        ) + &line(1, "do not record this: the safe code is plums", said_now()),
    )
    .unwrap();
    crate::watcher::ingest_file(&s, &path, true).unwrap();
    let llm = Echo::default();
    assert_eq!(drain_once(&s, &llm, None).unwrap(), 0);
    assert!(
        llm.seen.lock().unwrap().is_empty(),
        "read before it settled"
    );

    s.lock()
        .unwrap()
        .set_session_mode_by_agent("q", crate::mode::Choice::Off)
        .unwrap();
    s.lock().unwrap().make_jobs_due();
    assert_eq!(drain_once(&s, &llm, None).unwrap(), 1);
    assert_eq!(
        labelled(&s),
        vec![("we deploy on fridays".to_string(), None)]
    );
    let seen = llm.seen.lock().unwrap();
    assert!(seen.iter().all(|c| !c.contains("plums")), "{seen:?}");
}

/// A stretch queued while its session keeps nothing is closed without
/// a call, as a discarded one's is.
#[test]
fn a_no_record_session_is_not_extracted() {
    let s = Arc::new(Mutex::new(store()));
    s.lock()
        .unwrap()
        .set_session_mode("off", crate::mode::Choice::Off)
        .unwrap();
    let path = transcript("off.jsonl");
    std::fs::write(
        &path,
        r#"{"type":"user","uuid":"u","sessionId":"off","message":{"role":"user","content":"we deploy on fridays"}}"#.to_string() + "\n",
    )
    .unwrap();
    let end = std::fs::metadata(&path).unwrap().len();
    s.lock()
        .unwrap()
        .enqueue(
            "extract",
            &serde_json::json!({"path": path, "start": 0, "end": end, "project": "/w", "session_id": "off"}),
        )
        .unwrap();
    let mock = MockExtractor::returning(vec![candidate("We deploy on Fridays.", None)]);
    assert_eq!(drain_once(&s, &mock, None).unwrap(), 0);
    assert!(mock.seen.lock().unwrap().is_empty(), "sent to the model");
    assert_eq!(
        s.lock().unwrap().due_jobs("extract").unwrap(),
        0,
        "left queued"
    );
}

/// What extraction reads from a work session is written work, and on the
/// same subject a personal session's fact and a work session's stand
/// side by side: neither replaces, confirms or is asked about the other.
#[test]
fn a_work_session_s_extraction_is_labelled_work() {
    let s = Arc::new(Mutex::new(store()));
    s.lock()
        .unwrap()
        .set_session_mode("w", crate::mode::Choice::Work)
        .unwrap();
    let job = |session: &str| {
        let path = transcript(&format!("{session}-mode.jsonl"));
        let line = serde_json::json!({"type": "user", "uuid": "u", "sessionId": session,
            "message": {"role": "user", "content": "we deploy on some weekday"}});
        std::fs::write(&path, format!("{line}\n")).unwrap();
        let end = std::fs::metadata(&path).unwrap().len();
        s.lock()
            .unwrap()
            .enqueue(
                "extract",
                &serde_json::json!({"path": path, "start": 0, "end": end,
                    "project": "/w", "session_id": session}),
            )
            .unwrap();
    };
    job("p");
    let mock = MockExtractor::returning(vec![candidate(
        "Deploys happen on Thursdays.",
        Some("deploy day"),
    )]);
    assert_eq!(drain_once(&s, &mock, None).unwrap(), 1);
    // A model asked would call the two the same fact changed; it is
    // never asked, as the personal fact is no neighbour of a work one.
    struct NoQuestions;
    impl Extractor for NoQuestions {
        fn extract(&self, _c: &str) -> Result<Vec<Extracted>> {
            Ok(vec![candidate(
                "Deploys happen on Tuesdays.",
                Some("deploy day"),
            )])
        }
        fn relate(&self, pairs: &[(String, String)]) -> Result<Vec<Relation>> {
            panic!("asked across modes: {pairs:?}")
        }
        fn describe(&self) -> String {
            "no questions".into()
        }
    }
    job("w");
    assert_eq!(drain_once(&s, &NoQuestions, None).unwrap(), 1);
    let mut rows: Vec<(String, Option<String>, String)> = s
        .lock()
        .unwrap()
        .list(&ListFilter::default())
        .unwrap()
        .into_iter()
        .map(|m| (m.content, m.scope, m.status))
        .collect();
    rows.sort();
    assert_eq!(
        rows,
        vec![
            ("Deploys happen on Thursdays.".into(), None, "active".into()),
            (
                "Deploys happen on Tuesdays.".into(),
                Some("work:me".into()),
                "active".into()
            ),
        ]
    );
}
