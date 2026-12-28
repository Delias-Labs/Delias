//! Performance gates.
//!
//! Two kinds, because they fail for different reasons.
//!
//! The **plan assertions** are exact and machine-independent. "Does this query
//! sort the whole table to return one page" has the same answer on a laptop
//! and on a shared CI runner, and it is the question that mattered: a listing
//! once cost the same for one row as for five hundred, because the cost was a
//! sort rather than the rows. No stopwatch would have caught that reliably —
//! at the handful a fresh install has, the sort is free either way.
//!
//! The **timing ceilings** are deliberately loose. A shared runner is several
//! times slower than a laptop and occasionally pauses altogether, so these are
//! set to catch a collapse rather than a slowdown, and they compare medians
//! rather than tails. The honest numbers live in docs/performance.md and are measured
//! on real hardware.
//!
//! Run in release: timings in a debug build measure the debug build.

use delias::llm::EMBED_DIMS;
use delias::store::{ListFilter, NewMemory, Scopes, Store, View};
use std::time::Instant;

/// Enough rows that an unindexed sort is visibly different from an index walk,
/// and few enough that seeding does not dominate the suite.
const SCALE: usize = 20_000;

const WORDS: [&str; 16] = [
    "deploy",
    "pipeline",
    "cache",
    "postgres",
    "redis",
    "migration",
    "rollback",
    "lint",
    "worktree",
    "branch",
    "review",
    "budget",
    "staging",
    "replica",
    "schema",
    "cursor",
];

mod common;

/// One database per test, in a directory of its own that goes with the test.
fn seeded(name: &str) -> Store {
    seeded_with(name, SCALE)
}

fn seeded_with(name: &str, memories: usize) -> Store {
    let dir = common::scratch("delias-perf");
    let path = dir.join(format!("{name}.db"));
    // Encrypted as a real store is, its key in a file rather than the Keychain.
    let key = delias::encrypt::Place::File(dir.join(format!("{name}.key")));
    let mut store = Store::open_keyed(&path, &key).unwrap();

    // The global memory last stored in each scope, for project rows to shadow.
    let mut globals = std::collections::HashMap::new();
    for i in 0..memories {
        let mut m = NewMemory::new(format!(
            "{} {} — note {i}",
            WORDS[i % WORDS.len()],
            WORDS[(i * 7) % WORDS.len()]
        ));
        m.subject = Some(format!("topic {}", i % 400));
        // A tenth on the global shelf, and a third labelled with one of five
        // scopes, as a team install holds them.
        m.project = (i % 10 != 0).then(|| format!("/home/dev/project-{}", i % 20));
        m.scope = (i % 3 == 0).then(|| format!("team:t{}", i % 5));
        if m.project.is_some() && i % 7 == 0 {
            m.shadows = globals.get(&m.scope).cloned();
        }
        let (global, scope) = (m.project.is_none(), m.scope.clone());
        let id = store.insert(m).unwrap().id;
        if global {
            globals.insert(scope, id);
        }
    }
    store
}

/// Vectors for every row, so the scan is measured at full width.
fn embed_all(store: &Store) {
    let rows = store.unembedded(i64::MAX).unwrap();
    store.conn.execute_batch("BEGIN").unwrap();
    for (i, (id, _)) in rows.iter().enumerate() {
        store.set_embedding(id, &vector(i)).unwrap();
    }
    store.conn.execute_batch("COMMIT").unwrap();
}

fn vector(i: usize) -> Vec<f32> {
    let v: Vec<f32> = (0..EMBED_DIMS)
        .map(|d| (((i * 31 + d * 7) % 1000) as f32 / 1000.0) - 0.5)
        .collect();
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.iter().map(|x| x / norm).collect()
}

fn median_ms(runs: usize, mut f: impl FnMut()) -> f64 {
    for _ in 0..10 {
        f();
    }
    let mut ts: Vec<f64> = (0..runs)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    ts.sort_by(|a, b| a.partial_cmp(b).unwrap());
    ts[ts.len() / 2]
}

#[test]
fn the_hot_queries_never_sort_the_whole_table() {
    let mut store = seeded("plans");

    let listings = [
        ("everything, newest first", ListFilter::default()),
        (
            "one project",
            ListFilter {
                view: View::exactly(Some("/home/dev/project-3".into())),
                ..Default::default()
            },
        ),
        (
            "one project, one type",
            ListFilter {
                view: View::exactly(Some("/home/dev/project-3".into())),
                kind: Some("semantic".into()),
                ..Default::default()
            },
        ),
        (
            "a project with the global shelf",
            ListFilter {
                view: View::in_project("/home/dev/project-3"),
                ..Default::default()
            },
        ),
    ];

    for (what, filter) in listings {
        let plan = store.explain_list(&filter).unwrap();
        assert!(
            !plan.contains("TEMP B-TREE"),
            "listing {what} sorts every matching row to return one page.\n\
             An index has to carry the ORDER BY, not only the WHERE.\n\
             plan:\n{plan}"
        );
    }

    // Session start waits on this one, so it is the least affordable place for
    // a scan that grows with the store.
    let plan = store.explain_context("/home/dev/project-3").unwrap();
    assert!(
        !plan.contains("SCAN memories"),
        "context injection scans the whole table:\n{plan}"
    );

    // Every recall by meaning reads these rows; an OR here once put it on
    // the status index and read the whole store to keep one project's share.
    let plan = store
        .explain_nearest(&View::in_project("/home/dev/project-3"))
        .unwrap();
    assert!(
        plan.lines()
            .filter(|l| l.starts_with("SEARCH memories") && l.contains("project=?"))
            .count()
            == 2,
        "the vector search does not look its rows up by project:\n{plan}"
    );

    // A keyword recall looks its rows up the same way, and a reader that
    // names its scopes finds them in the index without reading a row.
    let in_project = ListFilter {
        view: View::in_project("/home/dev/project-3"),
        ..Default::default()
    };
    let keyword = store.explain_allowed(&in_project).unwrap();
    assert!(
        keyword
            .lines()
            .filter(|l| l.starts_with("SEARCH memories") && l.contains("project=?"))
            .count()
            == 2,
        "the keyword recall does not look its rows up by project:\n{keyword}"
    );
    let named = ListFilter {
        view: View {
            scopes: Scopes::AnyOf(vec!["team:t1".into(), "team:t2".into()]),
            ..View::in_project("/home/dev/project-3")
        },
        ..Default::default()
    };
    let scoped = store.explain_allowed(&named).unwrap();
    assert!(
        scoped
            .lines()
            .filter(|l| l.contains("COVERING INDEX idx_mem_scope") && l.contains("scope=?"))
            .count()
            == 2,
        "a reader naming its scopes reads rows to check their labels:\n{scoped}"
    );

    // A work session's view is one label, read the same way.
    store
        .set_session_mode("w", delias::mode::Choice::Work)
        .unwrap();
    let work = ListFilter {
        view: View {
            scopes: store
                .view_of(&delias::mode::Who {
                    session: Some("w".into()),
                    ..Default::default()
                })
                .unwrap(),
            ..View::in_project("/home/dev/project-3")
        },
        ..Default::default()
    };
    let at_work = store.explain_allowed(&work).unwrap();
    assert!(
        at_work
            .lines()
            .filter(|l| l.contains("COVERING INDEX idx_mem_scope") && l.contains("scope=?"))
            .count()
            == 2,
        "a work session reads rows to check their labels:\n{at_work}"
    );
    assert!(
        at_work
            .lines()
            .filter(|l| l.contains("COVERING INDEX idx_mem_pins"))
            .count()
            == 2,
        "a work session reads rows to find the pinned rules:\n{at_work}"
    );
    // Every way a reader of named scopes reads, with a project or without:
    // what was shared with it is found from the grants and each memory by its
    // id, and a work session's rules come off their own index. Never out of
    // the rest of the store.
    use delias::store::Shelf;
    for scopes in [&work.view.scopes, &named.view.scopes] {
        for (project, shelf) in [
            (Some("/home/dev/project-3"), Shelf::WithGlobal),
            (Some("/home/dev/project-3"), Shelf::Own),
            (None, Shelf::WithGlobal),
            (None, Shelf::Global),
        ] {
            let view = View {
                project: project.map(str::to_string),
                shelf,
                scopes: scopes.clone(),
            };
            let mut plans = vec![store.explain_nearest(&view).unwrap()];
            for kind in [None, Some("procedural".to_string())] {
                for status in [None, Some("all".to_string()), Some("superseded".into())] {
                    let filter = ListFilter {
                        view: view.clone(),
                        kind: kind.clone(),
                        status,
                        ..Default::default()
                    };
                    plans.push(store.explain_list(&filter).unwrap());
                    plans.push(store.explain_allowed(&filter).unwrap());
                }
            }
            let shelves = match (project, shelf) {
                (Some(_), Shelf::WithGlobal) => 2,
                _ => 1,
            };
            let rules = match scopes {
                Scopes::Work(_) => shelves,
                _ => 0,
            };
            for plan in plans {
                let what = format!("{scopes:?} {project:?} {shelf:?}");
                assert_eq!(
                    plan.matches("idx_mem_pins").count(),
                    rules,
                    "{what}: other rows are read looking for the pinned rules:\n{plan}"
                );
                assert_eq!(
                    plan.matches("SEARCH memories USING INDEX sqlite_autoindex_memories_1 (id=?)")
                        .count(),
                    shelves,
                    "{what}: other rows are read looking for the shared ones:\n{plan}"
                );
                // Once more where a project's memories may hide a global one.
                assert_eq!(
                    plan.matches("SEARCH memory_audience USING PRIMARY KEY (scope=?")
                        .count(),
                    shelves + shelves / 2,
                    "{what}: the grants are not found by scope:\n{plan}"
                );
                assert!(
                    !plan.contains("SCAN memory_audience"),
                    "{what}: every grant is read:\n{plan}"
                );
            }
        }
    }

    // The indicator asks this about a session every second or so.
    let saved = store.explain_saved_in().unwrap();
    assert!(
        saved.contains("COVERING INDEX idx_mem_session"),
        "counting one session's memories reads every row:\n{saved}"
    );

    // Every read with the global shelf hides the global memories the
    // project's own have replaced there. Those few links are looked up on
    // their own index, and what they point at by id.
    let reads = [
        plan,
        store.explain_context("/home/dev/project-3").unwrap(),
        keyword,
        scoped,
        store.explain_list(&in_project).unwrap(),
    ];
    for plan in reads {
        assert!(
            plan.lines()
                .any(|l| l.starts_with("SEARCH p USING COVERING INDEX idx_mem_shadows")),
            "shadowing does not find its links on their index:\n{plan}"
        );
        assert!(
            plan.lines()
                .any(|l| l.starts_with("SEARCH g USING") && l.contains("(id=?)")),
            "shadowing does not look up what a link names by id:\n{plan}"
        );
        assert!(
            !plan.contains("SCAN p") && !plan.contains("SCAN g"),
            "shadowing scans the table:\n{plan}"
        );
    }
}

#[test]
/// The vector search is a full scan on purpose — no index, no extension, no
/// second structure to keep in step with the rows. That is only defensible
/// while the scan is cheap, so the scan is measured.
#[cfg_attr(debug_assertions, ignore = "a debug build is ten times slower")]
fn the_vector_scan_is_cheaper_than_an_index_would_be() {
    let store = seeded("vectors");
    embed_all(&store);
    let query: Vec<f32> = {
        let v: Vec<f32> = (0..EMBED_DIMS)
            .map(|d| ((d % 13) as f32 / 13.0) - 0.5)
            .collect();
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.iter().map(|x| x / n).collect()
    };

    // Floor of -1: this measures the scan, so nothing should be filtered out
    // before it has been compared.
    let found = store.nearest(&query, -1.0, &View::default(), 10).unwrap();
    assert!(found.len() <= 10);

    let ms = median_ms(30, || {
        store.nearest(&query, -1.0, &View::default(), 10).unwrap();
    });
    println!("vector scan over {SCALE} memories: {ms:7.2} ms");
    assert!(
        ms < 250.0,
        "a {SCALE}-row scan took {ms:.1}ms; past this an index starts paying for itself"
    );
}

#[test]
fn recall_and_listing_stay_fast_at_scale() {
    let store = seeded("timing");
    let project = "/home/dev/project-3".to_string();

    // Ceilings are several times the measured figures on real hardware (see
    // the budget table in docs/performance.md), because a shared runner is slower and
    // sometimes stalls. These catch a collapse, not a regression.
    /// What to run, the ceiling in milliseconds, and how to run it.
    type Check<'a> = (&'a str, f64, Box<dyn Fn() + 'a>);

    let checks: [Check; 4] = [
        (
            "list, unfiltered",
            60.0,
            Box::new(|| {
                store
                    .list(&ListFilter {
                        limit: Some(100),
                        ..Default::default()
                    })
                    .unwrap();
            }),
        ),
        (
            "list, by project",
            60.0,
            Box::new(|| {
                store
                    .list(&ListFilter {
                        view: View::exactly(Some(project.clone())),
                        limit: Some(100),
                        ..Default::default()
                    })
                    .unwrap();
            }),
        ),
        (
            "recall, two words",
            150.0,
            Box::new(|| {
                store
                    .search("cache rollback", &ListFilter::default())
                    .unwrap();
            }),
        ),
        (
            "context for injection",
            60.0,
            Box::new(|| {
                store
                    .context_for(&View::in_project(&project), 2000)
                    .unwrap();
            }),
        ),
    ];

    let mut failures = Vec::new();
    for (what, ceiling, run) in checks {
        let ms = median_ms(60, run);
        println!("{what:24} {ms:7.2} ms   (ceiling {ceiling} ms)");
        if ms > ceiling {
            failures.push(format!("{what}: {ms:.2}ms over the {ceiling}ms ceiling"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Text whose words fall as they do in what people write, a few in most of
/// it and most in little: how much of an archive a search ranks by word
/// depends on nothing else.
fn prose() -> impl FnMut(usize) -> String {
    let mut seed = 7u64;
    let mut random = move || {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as f64 / (1u64 << 31) as f64
    };
    let mut pick = |from: &[u8]| from[(random() * from.len() as f64) as usize] as char;
    let words: Vec<String> = (0..20_000)
        .map(|i| {
            (0..2 + i % 3)
                .map(|_| format!("{}{}", pick(b"bdfgklmnprstvz"), pick(b"aeiou")))
                .collect()
        })
        .collect();
    move |n| {
        (0..n)
            .map(|_| words[(20_000f64.powf(random()) - 1.0) as usize].as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Every recall looks through the conversations too, and there are more of
/// those than of memories.
#[test]
#[cfg_attr(debug_assertions, ignore = "a debug build is ten times slower")]
fn recall_stays_fast_with_an_archive_beside_the_memories() {
    use delias::archive::{self, Ask};
    use std::sync::{Arc, Mutex};

    const SESSIONS: usize = 57;
    let store = seeded_with("archive", 10_000);
    embed_all(&store);
    let store = Arc::new(Mutex::new(store));
    let dir = common::scratch("delias-perf");
    let mut words = prose();
    for session in 0..SESSIONS {
        let path = dir.join(format!("{session}.jsonl"));
        let lines: String = (0..1_000)
            .map(|i| {
                let line = serde_json::json!({
                    "type": if i % 2 == 0 { "user" } else { "assistant" },
                    "uuid": format!("{session}-{i}"),
                    "sessionId": format!("session-{session}"),
                    "cwd": "/home/dev/project-3",
                    "timestamp": "2026-12-01T10:00:00.000Z",
                    "message": { "content": words(20 + (i * 37) % 200) },
                });
                format!("{line}\n")
            })
            .collect();
        std::fs::write(&path, &lines).unwrap();
        let job = serde_json::json!({ "path": path, "start": 0, "end": lines.len() });
        store.lock().unwrap().enqueue(archive::JOB, &job).unwrap();
    }
    let pages = |s: &Store| -> i64 {
        let of = |what| s.conn.query_row(what, [], |r| r.get::<_, i64>(0)).unwrap();
        (of("PRAGMA page_count") - of("PRAGMA freelist_count")) * 4096
    };
    let before = pages(&store.lock().unwrap());
    while archive::run_next(&store).unwrap() {}
    let store = Arc::into_inner(store).unwrap().into_inner().unwrap();
    loop {
        let batch = archive::unembedded(&store, 1_000).unwrap();
        if batch.is_empty() {
            break;
        }
        store.conn.execute_batch("BEGIN").unwrap();
        for (id, text) in batch {
            archive::set_embedding(&store, id, &text, &vector(id as usize)).unwrap();
        }
        store.conn.execute_batch("COMMIT").unwrap();
    }
    let passages = archive::counts(&store).unwrap()["passages"]
        .as_i64()
        .unwrap();
    assert!(passages >= 50_000, "only {passages} passages");
    println!(
        "{passages} passages, {} bytes each on disk with all that finds them",
        (pages(&store) - before) / passages
    );

    let filter = ListFilter {
        view: View::in_project("/home/dev/project-3"),
        ..Default::default()
    };
    // No floor: all of it is compared, and what is found is read.
    let floor = -1.0;
    let mut ms: Vec<f64> = (0..100)
        .map(|i| {
            let query = words(if i % 2 == 0 { 2 } else { 12 });
            let asked = vector(i);
            let t = Instant::now();
            let ask = Ask::recall(&query, &filter.view);
            let by_word = ask.by_word(&store).unwrap();
            let keyword = store.keyword_side(&query, &filter).unwrap();
            let near = store.meaning_side(Some((&asked, floor)), &filter).unwrap();
            store.fuse(keyword, near, &filter).unwrap();
            let found = ask.found(&store, by_word, Some((&asked, floor))).unwrap();
            assert_eq!(found.len(), archive::RECALL);
            t.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    ms.sort_by(f64::total_cmp);
    println!(
        "recall over 10000 memories and {passages} passages: median {:.1} ms, p95 {:.1} ms",
        ms[50], ms[95]
    );
    // A collapse, as everywhere here: some runners take 2.6 times what others
    // do. What keeps it fast is pinned exactly beside it in `src/archive.rs`:
    // the size of a vector, and how many passages are ranked by word.
    assert!(ms[50] < 200.0, "median {:.1} ms", ms[50]);
}
