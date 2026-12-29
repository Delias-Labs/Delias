mod places;
mod scopes;
mod sessions;

use super::schema::{BASE, MIGRATIONS};
use super::*;
use std::path::Path;

fn store() -> Store {
    Store::open(&scratch("delias-test").join("t.db")).unwrap()
}

fn hits(s: &Store, q: &str) -> Vec<String> {
    s.search(q, &ListFilter::default())
        .unwrap()
        .into_iter()
        .map(|h| h.memory.content)
        .collect()
}

/// A filtered recall ranks as many of the best matches as the share its
/// filter lets through calls for: a project's memory ranked
/// behind hundreds of other projects' is still found, with the global
/// shelf beside it and the type filter kept, in bm25 order.
#[test]
fn a_filtered_recall_reaches_past_other_projects_matches() {
    let mut s = store();
    for i in 0..600 {
        let mut n = NewMemory::new(format!("deploy deploy deploy note {i}"));
        n.project = Some("/other".into());
        s.insert(n).unwrap();
    }
    let mut own =
        NewMemory::new("we deploy from the release branch after a long review of everything");
    own.project = Some("/mine".into());
    own.kind = "procedural".into();
    s.insert(own).unwrap();
    let mut global = NewMemory::new("deploy only on weekdays");
    global.kind = "procedural".into();
    s.insert(global).unwrap();
    let mut wrong_kind = NewMemory::new("deploy happened on friday");
    wrong_kind.project = Some("/mine".into());
    wrong_kind.kind = "episodic".into();
    s.insert(wrong_kind).unwrap();

    let filter = |kind: Option<&str>| ListFilter {
        view: View::in_project("/mine"),
        kind: kind.map(String::from),
        limit: Some(5),
        ..Default::default()
    };
    let found = s.search("deploy", &filter(None)).unwrap();
    let texts: Vec<&str> = found.iter().map(|h| h.memory.content.as_str()).collect();
    assert_eq!(found.len(), 3, "{texts:?}");
    assert!(texts.iter().all(|t| !t.contains("note")), "{texts:?}");
    assert!(found.windows(2).all(|w| w[0].score >= w[1].score));

    let procedural = s.search("deploy", &filter(Some("procedural"))).unwrap();
    assert_eq!(procedural.len(), 2);
    assert!(procedural.iter().all(|h| h.memory.kind == "procedural"));

    let unfiltered = s
        .search(
            "deploy",
            &ListFilter {
                limit: Some(5),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(unfiltered.len(), 5);
}

/// A memory moved to the global shelf is recalled from every project, and
/// moved back belongs to one again; a forgotten row is not moved.
#[test]
fn a_memory_moves_between_shelves() {
    let mut s = store();
    let mut n = NewMemory::new("prefers short answers");
    n.project = Some("/a".into());
    let m = s.insert(n).unwrap();
    let in_b = |s: &Store| {
        !s.search(
            "short answers",
            &ListFilter {
                view: View::in_project("/b"),
                ..Default::default()
            },
        )
        .unwrap()
        .is_empty()
    };
    assert!(!in_b(&s));
    assert!(s.move_to(&m.id, None).unwrap());
    assert!(in_b(&s), "a global memory is recalled from another project");
    assert!(s.move_to(&m.id, Some("/a")).unwrap());
    assert!(!in_b(&s));
    s.forget(&m.id, false).unwrap();
    assert!(
        !s.move_to(&m.id, None).unwrap(),
        "a forgotten row is not moved"
    );
}

fn team(content: &str) -> NewMemory {
    let mut n = NewMemory::new(content);
    n.scope = Some("team:core".into());
    n
}

/// What `view` lists, by content.
fn listed(s: &Store, view: View) -> Vec<String> {
    let mut got: Vec<String> = s
        .list(&ListFilter {
            view,
            ..Default::default()
        })
        .unwrap()
        .into_iter()
        .map(|m| m.content)
        .collect();
    got.sort();
    got
}

fn any_of(labels: &[&str]) -> Scopes {
    Scopes::AnyOf(labels.iter().map(|l| l.to_string()).collect())
}

/// Put in a memory of `scope`, in `project` or on the global shelf.
fn put(s: &mut Store, content: &str, project: Option<&str>, scope: Option<&str>) -> Memory {
    let mut n = NewMemory::new(content);
    n.project = project.map(str::to_string);
    n.scope = scope.map(str::to_string);
    s.insert(n).unwrap()
}

#[test]
fn one_long_memory_does_not_empty_the_context() {
    let mut s = store();
    let mut big = NewMemory::new("x".repeat(1_900));
    big.confidence = 1.0;
    s.insert(big).unwrap();
    s.insert(NewMemory::new("the deploy runs on GitHub Actions"))
        .unwrap();
    let ctx = s.context_for(&View::in_project("/w"), 500).unwrap();
    assert!(ctx.iter().any(|m| m.content.contains("GitHub Actions")));
}

#[test]
fn only_a_current_memory_can_be_replaced() {
    let mut s = store();
    let a = s.insert(NewMemory::new("budget is $50K")).unwrap();
    s.supersede(&a.id, NewMemory::new("budget is $70K"))
        .unwrap()
        .unwrap();
    assert!(
        s.supersede(&a.id, NewMemory::new("budget is $90K"))
            .unwrap()
            .is_none()
    );
    let f = s.insert(NewMemory::new("uses pnpm")).unwrap();
    s.forget(&f.id, false).unwrap();
    assert!(
        s.supersede(&f.id, NewMemory::new("uses npm"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn an_edit_drops_the_old_vector() {
    let mut s = store();
    let m = s.insert(NewMemory::new("the database is MySQL")).unwrap();
    s.set_embedding(&m.id, &[0.1, 0.2]).unwrap();
    s.edit(&m.id, Some("the database is Postgres".into()), None)
        .unwrap();
    assert_eq!(s.embedding_coverage().unwrap().0, 0);
}

#[test]
fn an_edit_moves_neither_a_pin_nor_an_older_version_in_time() {
    let mut s = store();
    let at = |text: &str, agent: &str| NewMemory {
        said_at: Some(1_000),
        agent: agent.into(),
        ..NewMemory::new(text)
    };
    let pin = s.insert(at("never push on Fridays", RETOLD)).unwrap();
    let old = s.insert(at("budget is $50K", "")).unwrap();
    s.supersede(&old.id, NewMemory::new("budget is $70K"))
        .unwrap();
    for id in [pin.id, old.id] {
        let edited = s.edit(&id, Some("as corrected".into()), None).unwrap();
        assert_eq!(edited.unwrap().said_at, Some(1_000));
    }
}

/// A fact with two earlier versions — one it replaced, one said earlier
/// and distilled later — is one history: shown whole, forgotten whole.
#[test]
fn a_branching_history_is_forgotten_whole() {
    let mut s = store();
    let march = s.insert(NewMemory::new("budget is $50K")).unwrap();
    let may = s
        .supersede(&march.id, NewMemory::new("budget is now $70K"))
        .unwrap()
        .unwrap();
    let feb = s
        .record_superseded(NewMemory::new("budget is $40K"), &may.id)
        .unwrap()
        .unwrap();
    let again = s
        .record_superseded(NewMemory::new("budget is $40K"), &may.id)
        .unwrap()
        .unwrap();
    assert_eq!(feb.id, again.id, "the same old wording is kept once");
    assert_eq!(s.chain(&may.id).unwrap().len(), 3);
    assert!(s.forget(&may.id, true).unwrap());
    for id in [&march.id, &may.id, &feb.id] {
        assert!(s.get(id).unwrap().is_none(), "{id} survived a hard forget");
    }
}

/// A memory from before `said_at` existed has it NULL, and search must
/// still work on it.
#[test]
fn search_works_on_memories_without_a_said_at() {
    let mut s = store();
    let m = s
        .insert(NewMemory::new("the deploy runs on GitHub Actions"))
        .unwrap();
    s.conn
        .execute("UPDATE memories SET said_at = NULL WHERE id = ?1", [&m.id])
        .unwrap();
    let hits = s.search("deploy", &ListFilter::default()).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(
        hits[0].score.abs() < 1e6,
        "score read from the wrong column: {}",
        hits[0].score
    );
}

#[test]
fn only_history_is_offered_back() {
    let s = store();
    let c = Cursor {
        inode: None,
        offset: 100,
        session_id: None,
    };
    s.park_cursor("/history.jsonl", &c).unwrap();
    s.set_cursor("/paused.jsonl", &c).unwrap();
    assert_eq!(
        s.parked_history().unwrap(),
        vec![("/history.jsonl".to_string(), 100)]
    );
    s.clear_history_end("/history.jsonl").unwrap();
    assert!(s.parked_history().unwrap().is_empty());
}

#[test]
/// The other half of the performance gate: proof that its assertion can
/// fail. A check that passes whether or not the thing it guards is present
/// guards nothing, which is a mistake worth only making once.
fn the_listing_index_is_what_keeps_the_sort_away() {
    let mut s = store();
    for i in 0..500 {
        s.insert(NewMemory::new(format!("note {i}"))).unwrap();
    }
    let with = s.explain_list(&ListFilter::default()).unwrap();
    assert!(
        !with.contains("TEMP B-TREE"),
        "plan with the index:\n{with}"
    );

    s.conn.execute_batch("DROP INDEX idx_mem_recent").unwrap();
    let without = s.explain_list(&ListFilter::default()).unwrap();
    assert!(
        without.contains("TEMP B-TREE"),
        "dropping the index must bring the sort back, or the gate is \
         asserting something that was never in question:\n{without}"
    );
}

#[test]
/// The point of the change: repetition has to be able to outweigh one
/// confident telling, because the extractor's number is an opinion about a
/// single statement and repetition is evidence. It should take several
/// tellings, though — one confident statement is evidence too.
fn repetition_eventually_outweighs_one_confident_telling() {
    let mut s = store();
    let mut sure = NewMemory::new("the deploy pipeline runs on GitHub Actions");
    sure.confidence = 0.92;
    let sure = s.insert(sure).unwrap();

    let mut hedged = NewMemory::new("the team stands up at 10:15");
    hedged.confidence = 0.60;
    let hedged = s.insert(hedged).unwrap();
    let sure = s.get(&sure.id).unwrap().unwrap();

    // One restatement is not enough to overtake conviction.
    let after_one = s.corroborate(&hedged.id, 0.60).unwrap();
    assert!(after_one < sure.confidence, "{after_one:.3}");

    // Persistence is.
    let mut told = 1;
    while s.get(&hedged.id).unwrap().unwrap().confidence <= sure.confidence {
        s.corroborate(&hedged.id, 0.60).unwrap();
        told += 1;
        assert!(
            told < 20,
            "repetition never caught up, which defeats the point"
        );
    }
    let hedged = s.get(&hedged.id).unwrap().unwrap();
    assert_eq!(hedged.corroborations, told);
    assert_eq!(
        told, 5,
        "the calibration, pinned so a change to it is deliberate"
    );
}

#[test]
/// A memory extracted from a transcript is evidence that something was
/// said, never proof that it is true, so certainty is unreachable however
/// often it is repeated.
fn corroboration_approaches_certainty_without_arriving() {
    let mut c = 0.5;
    for _ in 0..200 {
        c = corroborated(c, 0.5);
        assert!(c < 1.0, "confidence reached {c}");
    }
    assert!(c > 0.97, "but it should get close: {c}");

    // Diminishing: the second telling adds less than the first.
    let first = corroborated(0.5, 0.5) - 0.5;
    let second = corroborated(corroborated(0.5, 0.5), 0.5) - corroborated(0.5, 0.5);
    assert!(second < first);
}

#[test]
/// Asking about something never discussed has to come back empty. Joining
/// every token with OR meant "the" and "is" matched most of the store, so
/// the answer to an unrelated question was five confident-looking rows.
fn a_question_about_nothing_we_know_returns_nothing() {
    let mut s = store();
    for text in [
        "the deploy pipeline runs on GitHub Actions",
        "the user prefers pnpm over npm",
        "budget is $70K with the deadline in May",
    ] {
        s.insert(NewMemory::new(text)).unwrap();
    }
    assert!(hits(&s, "what is the airspeed of a swallow").is_empty());
    assert!(hits(&s, "what about the thing that is on it").is_empty());

    // And the words that carry meaning still work.
    assert_eq!(hits(&s, "what is the deploy pipeline").len(), 1);
}

#[test]
fn insert_is_searchable() {
    let mut s = store();
    s.insert(NewMemory::new("budget is $50K")).unwrap();
    assert_eq!(hits(&s, "budget"), vec!["budget is $50K"]);
    assert!(hits(&s, "unrelated").is_empty());
}

#[test]
fn supersede_replaces_not_appends() {
    let mut s = store();
    let old = s.insert(NewMemory::new("budget is $50K")).unwrap();
    let new = s
        .supersede(&old.id, NewMemory::new("budget is $70K"))
        .unwrap()
        .unwrap();

    // Only the new fact is findable; the old one survives as history.
    assert_eq!(hits(&s, "budget"), vec!["budget is $70K"]);
    let old = s.get(&old.id).unwrap().unwrap();
    assert_eq!(old.status, "superseded");
    assert_eq!(old.superseded_by.as_deref(), Some(new.id.as_str()));

    // The chain reads oldest → newest from either end.
    let chain: Vec<String> = s
        .chain(&new.id)
        .unwrap()
        .into_iter()
        .map(|m| m.content)
        .collect();
    assert_eq!(chain, vec!["budget is $50K", "budget is $70K"]);
    assert_eq!(s.chain(&old.id).unwrap().len(), 2);
}

#[test]
fn supersede_missing_id_is_none() {
    let mut s = store();
    assert!(s.supersede("nope", NewMemory::new("x")).unwrap().is_none());
}

#[test]
fn forget_soft_hides_but_keeps() {
    let mut s = store();
    let m = s.insert(NewMemory::new("uses pnpm")).unwrap();
    assert!(s.forget(&m.id, false).unwrap());
    assert!(hits(&s, "pnpm").is_empty());
    assert_eq!(s.get(&m.id).unwrap().unwrap().status, "forgotten");
    assert!(!s.forget("nope", false).unwrap());
}

#[test]
fn forget_hard_removes_whole_chain() {
    let mut s = store();
    let a = s.insert(NewMemory::new("budget is $50K")).unwrap();
    let b = s
        .supersede(&a.id, NewMemory::new("budget is $70K"))
        .unwrap()
        .unwrap();
    let c = s
        .supersede(&b.id, NewMemory::new("budget is $90K"))
        .unwrap()
        .unwrap();

    assert!(s.forget(&c.id, true).unwrap());
    for id in [&a.id, &b.id, &c.id] {
        assert!(s.get(id).unwrap().is_none(), "row {id} should be gone");
    }
    assert!(hits(&s, "budget").is_empty());
}

#[test]
fn edit_reindexes_in_place() {
    let mut s = store();
    let m = s.insert(NewMemory::new("prefers npm")).unwrap();
    let edited = s
        .edit(
            &m.id,
            Some("prefers pnpm".into()),
            Some("package manager".into()),
        )
        .unwrap()
        .unwrap();

    assert_eq!(edited.version, 2);
    assert_eq!(edited.embedded, 0);
    assert_eq!(edited.id, m.id, "edit must not spawn a new record");
    assert_eq!(hits(&s, "pnpm"), vec!["prefers pnpm"]);
    assert!(
        hits(&s, "npm").is_empty(),
        "stale text must leave the index"
    );
    assert_eq!(hits(&s, "package manager"), vec!["prefers pnpm"]);
}

#[test]
fn edit_of_forgotten_row_stays_out_of_index() {
    let mut s = store();
    let m = s.insert(NewMemory::new("secret note")).unwrap();
    s.forget(&m.id, false).unwrap();
    s.edit(&m.id, Some("secret redacted".into()), None).unwrap();
    assert!(hits(&s, "secret").is_empty());
}

#[test]
fn list_filters_and_defaults_to_active() {
    let mut s = store();
    let mut a = NewMemory::new("project fact");
    a.project = Some("/tmp/p1".into());
    a.kind = "procedural".into();
    s.insert(a).unwrap();
    let b = s.insert(NewMemory::new("other fact")).unwrap();
    s.forget(&b.id, false).unwrap();

    assert_eq!(s.list(&ListFilter::default()).unwrap().len(), 1);
    assert_eq!(
        s.list(&ListFilter {
            status: Some("all".into()),
            ..Default::default()
        })
        .unwrap()
        .len(),
        2
    );
    assert_eq!(
        s.list(&ListFilter {
            view: View::exactly(Some("/tmp/p1".into())),
            ..Default::default()
        })
        .unwrap()
        .len(),
        1
    );
    assert_eq!(
        s.list(&ListFilter {
            kind: Some("semantic".into()),
            ..Default::default()
        })
        .unwrap()
        .len(),
        0
    );
}

#[test]
/// A drifted index is the worst failure this store has, because it looks
/// exactly like memory loss: the rows are all there, and search finds
/// nothing. Doctor has to notice and fix it without touching the rows.
fn a_drifted_search_index_is_detected_and_rebuilt() {
    let mut s = store();
    s.insert(NewMemory::new("the deploy pipeline runs on GitHub Actions"))
        .unwrap();
    s.insert(NewMemory::new("the user prefers pnpm over npm"))
        .unwrap();
    assert_eq!(s.fts_drift().unwrap(), (2, 2));
    assert_eq!(hits(&s, "pnpm").len(), 1);

    // Corrupt the mirror the way a bug at the choke point would.
    s.conn
        .execute(
            "INSERT INTO memories_fts(memories_fts) VALUES ('delete-all')",
            [],
        )
        .unwrap();
    assert_eq!(s.fts_drift().unwrap(), (2, 0));
    assert!(
        hits(&s, "pnpm").is_empty(),
        "this is what the user would experience as lost memory"
    );

    assert_eq!(s.fts_repair().unwrap(), 2);
    assert_eq!(s.fts_drift().unwrap(), (2, 2));
    assert_eq!(hits(&s, "pnpm").len(), 1);
}

#[test]
fn search_query_is_not_fts_syntax() {
    let mut s = store();
    s.insert(NewMemory::new("deploy uses NEAR protocol"))
        .unwrap();
    // Operators and punctuation in user input must not blow up or inject.
    for q in ["NEAR AND missing", "\"quoted", "deploy OR (", "*", "  "] {
        assert!(
            s.search(q, &ListFilter::default()).is_ok(),
            "query {q:?} errored"
        );
    }
    assert!(
        !hits(&s, "NEAR AND missing").is_empty(),
        "terms are OR-joined"
    );
}

#[test]
fn validation_rejects_junk() {
    assert!(NewMemory::new("ok").validate().is_ok());
    assert!(NewMemory::new("  ").validate().is_err());
    let mut m = NewMemory::new("x");
    m.kind = "vibes".into();
    assert!(m.validate().is_err());
    let mut m = NewMemory::new("x");
    m.confidence = 1.5;
    assert!(m.validate().is_err());
}

#[test]
fn migrate_is_idempotent() {
    let dir = scratch("delias-mig");
    let path = dir.join("t.db");
    let s = Store::open(&path).unwrap();
    assert_eq!(s.counts().unwrap()["memories"]["total"], 0);
    drop(s);
    Store::open(&path).unwrap();
}

/// What a store is made of, whatever steps made it: every table, virtual
/// and shadow ones included, column by column in order; every index and
/// trigger with its key and condition; the version; and the rows a new store
/// is given. Stored text is compared only with its whitespace folded, since
/// `ALTER TABLE ADD COLUMN` writes a table's text differently from `CREATE`.
fn schema_dump(conn: &Connection) -> String {
    let fold = |sql: &str| {
        let words = sql.split_whitespace().collect::<Vec<_>>().join(" ");
        ["(", ")", ","].iter().fold(words, |s, p| {
            s.replace(&format!(" {p}"), p).replace(&format!("{p} "), p)
        })
    };
    let rows = |sql: &str| -> Vec<Vec<String>> {
        let mut st = conn.prepare(sql).unwrap();
        let n = st.column_count();
        st.query_map([], |r| {
            (0..n)
                .map(|i| {
                    Ok(match r.get_ref(i)? {
                        rusqlite::types::ValueRef::Null => "NULL".to_string(),
                        rusqlite::types::ValueRef::Integer(v) => v.to_string(),
                        rusqlite::types::ValueRef::Real(v) => v.to_string(),
                        rusqlite::types::ValueRef::Text(t) => String::from_utf8_lossy(t).into(),
                        rusqlite::types::ValueRef::Blob(b) => format!("blob {}", b.len()),
                    })
                })
                .collect()
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    };
    let mut out = vec![format!(
        "user_version {}",
        rows("PRAGMA user_version")[0][0]
    )];
    for object in rows(
        "SELECT type, name, tbl_name, coalesce(sql, '') FROM sqlite_master ORDER BY type, name",
    ) {
        let [kind, name, table, sql] = &object[..] else {
            unreachable!()
        };
        out.push(format!("{kind} {name} on {table}"));
        match kind.as_str() {
            "table" if sql.starts_with("CREATE VIRTUAL") => out.push(format!("  {}", fold(sql))),
            "table" => {
                for col in rows(&format!("PRAGMA table_xinfo(\"{name}\")")) {
                    out.push(format!("  column {}", col.join(" | ")));
                }
                for key in rows(&format!("PRAGMA foreign_key_list(\"{name}\")")) {
                    out.push(format!("  foreign key {}", key[2..].join(" | ")));
                }
                // CHECK constraints and WITHOUT ROWID live only in the text.
                let text = fold(sql);
                for at in text.match_indices("CHECK") {
                    let rest = &text[at.0..];
                    let mut depth = 0;
                    let end = rest
                        .char_indices()
                        .find(|&(_, c)| {
                            depth += match c {
                                '(' => 1,
                                ')' => -1,
                                _ => 0,
                            };
                            c == ')' && depth == 0
                        })
                        .map_or(rest.len(), |(i, _)| i + 1);
                    out.push(format!("  {}", &rest[..end]));
                }
                if text.ends_with("WITHOUT ROWID") {
                    out.push("  WITHOUT ROWID".into());
                }
            }
            "index" => {
                out.push(format!("  {}", fold(sql)));
                for col in rows(&format!("PRAGMA index_xinfo(\"{name}\")")) {
                    out.push(format!("  key {}", col.join(" | ")));
                }
            }
            _ => out.push(format!("  {}", fold(sql))),
        }
    }
    for (key, value) in rows("SELECT key, value FROM meta ORDER BY key")
        .into_iter()
        .map(|r| (r[0].clone(), r[1].clone()))
    {
        // A moment, which differs from store to store.
        let value = if value.parse::<i64>().is_ok() {
            "<number>".into()
        } else {
            value
        };
        out.push(format!("meta {key} = {value}"));
    }
    for row in rows("SELECT kind, status FROM jobs ORDER BY id") {
        out.push(format!("job {}", row.join(" | ")));
    }
    for table in rows(
        "SELECT name FROM sqlite_master WHERE name LIKE '%\\_config' ESCAPE '\\' ORDER BY name",
    ) {
        for row in rows(&format!("SELECT * FROM \"{}\" ORDER BY 1", table[0])) {
            out.push(format!("{} {}", table[0], row.join(" | ")));
        }
    }
    out.join("\n") + "\n"
}

/// A new store is the shape every store of this version has. The golden was
/// written from the store the step-by-step migrations made; a change to the
/// schema changes it on purpose, with the step that makes the change.
#[test]
fn a_new_store_has_the_schema_of_its_version() {
    let s = store();
    let dump = schema_dump(&s.conn);
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/schema-v21.txt");
    if std::fs::read_to_string(&golden).ok().as_deref() != Some(dump.as_str()) {
        std::fs::write(golden.with_extension("txt.new"), &dump).unwrap();
        panic!(
            "the schema differs from {}: see .txt.new beside it",
            golden.display()
        );
    }
}

fn opens_whole(path: &Path) {
    let mut s = Store::open(path).unwrap();
    let added = s.insert(NewMemory::new("saved after it opened")).unwrap();
    assert!(s.share(&added.id, "team:core").is_ok());
    assert_eq!(hits(&s, "opened").len(), 1);
    assert_eq!(s.fts_drift().unwrap().0, s.fts_drift().unwrap().1);
}

/// A second process that finds the store new while the first, of this
/// version or a newer one, is making it waits, finds it made and opens it,
/// and so does everything after.
#[test]
fn a_store_two_processes_make_at_once_opens_in_both_and_ever_after() {
    let ours = BASE - 1 + MIGRATIONS.len() as i64;
    for reached in [ours, ours + 1] {
        let path = scratch(&format!("delias-race-{reached}")).join("t.db");
        let place = crate::encrypt::Place::for_store(&path).unwrap();
        let first = crate::encrypt::connect(&path, &place).unwrap();
        first.pragma_update(None, "journal_mode", "WAL").unwrap();
        first.execute_batch("BEGIN IMMEDIATE").unwrap();
        std::thread::scope(|s| {
            let second = s.spawn(|| Store::open(&path).map(drop));
            std::thread::sleep(std::time::Duration::from_millis(500));
            assert!(!second.is_finished(), "did not wait for the other process");
            for sql in MIGRATIONS {
                first.execute_batch(sql).unwrap();
            }
            first.pragma_update(None, "user_version", reached).unwrap();
            first.execute_batch("COMMIT").unwrap();
            second.join().unwrap().unwrap();
        });
        let left: i64 = first
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, reached);
        opens_whole(&path);
    }
}

/// What a development build from before the first release left is refused,
/// and nothing is written to it.
#[test]
fn a_store_from_before_the_first_release_is_refused_untouched() {
    let path = scratch("delias-unreleased").join("t.db");
    drop(Store::open(&path).unwrap());
    crate::encrypt::connect(&path, &crate::encrypt::Place::for_store(&path).unwrap())
        .unwrap()
        .pragma_update(None, "user_version", 14)
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    let err = format!("{:#}", Store::open(&path).err().unwrap());
    assert!(
        err.contains("development build from before the first release (schema 14)")
            && err.contains("dfddde3"),
        "{err}"
    );
    assert!(
        std::fs::read(&path).unwrap() == before,
        "the store was written"
    );
}

/// Built at run time, so this file carries nothing a scanner would flag.
fn fake_key() -> String {
    format!("sk-ant-api03-{}", "Zq9xL2mK7vB4".repeat(5))
}

/// No row holds the key, current or not, in content or subject, and no
/// term of the search index holds its random part.
fn nowhere(s: &Store, key: &str) -> bool {
    let count =
        |sql: &str, needle: &str| -> i64 { s.conn.query_row(sql, [needle], |r| r.get(0)).unwrap() };
    count(
        "SELECT COUNT(*) FROM memories WHERE instr(content, ?1) OR instr(coalesce(subject, ''), ?1)",
        key,
    ) == 0
        && count(
            "SELECT COUNT(*) FROM fts_vocab WHERE instr(term, ?1)",
            &key[key.len() - 12..].to_lowercase(),
        ) == 0
}

/// Every way a row is written keeps the memory and drops the key, and
/// the memory is found by what it says now.
#[test]
fn a_key_in_a_saved_memory_is_stored_redacted() {
    let key = fake_key();
    let mut s = store();
    let mut new = NewMemory::new(format!("the release job reads {key} from the vault"));
    new.subject = Some(format!("release key {key}"));
    let m = s.insert(new).unwrap();
    assert_eq!(
        m.content,
        "the release job reads [redacted anthropic-key] from the vault"
    );
    assert_eq!(
        s.get(&m.id).unwrap().unwrap().subject.as_deref(),
        Some("release key [redacted anthropic-key]")
    );
    assert_eq!(hits(&s, "redacted vault"), vec![m.content.clone()]);

    let newer = s
        .supersede(
            &m.id,
            NewMemory::new(format!("the release job reads {key} now")),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        newer.content,
        "the release job reads [redacted anthropic-key] now"
    );
    let old = s
        .record_superseded(NewMemory::new(format!("it once read {key}")), &newer.id)
        .unwrap()
        .unwrap();
    assert_eq!(old.content, "it once read [redacted anthropic-key]");
    // Told again, the old wording is recognised as the one already kept.
    let again = s
        .record_superseded(NewMemory::new(format!("it once read {key}")), &newer.id)
        .unwrap()
        .unwrap();
    assert_eq!(again.id, old.id);

    let edited = s
        .edit(
            &newer.id,
            Some(format!("moved to {key}")),
            Some(key.clone()),
        )
        .unwrap()
        .unwrap();
    assert_eq!(edited.content, "moved to [redacted anthropic-key]");
    assert_eq!(edited.subject.as_deref(), Some("[redacted anthropic-key]"));

    let mut row = edited.clone();
    row.id = Uuid::now_v7().to_string();
    row.content = format!("imported {key}");
    s.import(&[row.clone()]).unwrap();
    assert_eq!(
        s.get(&row.id).unwrap().unwrap().content,
        "imported [redacted anthropic-key]"
    );
    assert_eq!(hits(&s, "imported").len(), 1);

    assert!(nowhere(&s, &key));
    assert_eq!(s.fts_drift().unwrap().0, s.fts_drift().unwrap().1);
}

fn seed(s: &mut Store, content: &str, kind: &str, project: Option<&str>, conf: f64) -> Memory {
    let mut n = NewMemory::new(content);
    n.kind = kind.into();
    n.project = project.map(str::to_string);
    n.confidence = conf;
    n.source = "extraction".into();
    s.insert(n).unwrap()
}

/// A question in a language none of the memories is written in is ranked by
/// meaning alone, both ways round: what keyword search finds for it shares
/// only a name, and requiring its vote kept the note asked about from being
/// pushed. A question in the memories' own language still needs both.
#[test]
fn a_question_in_another_language_is_ranked_by_meaning() {
    let cases = [
        (
            [
                "Subagents run on opus and every brief starts with the worker file",
                "The Delias daemon listens on port 5757",
            ],
            "¿Con qué modelo trabajan los subagentes de Delias?",
        ),
        (
            [
                "Los subagentes trabajan con opus y cada encargo empieza por el archivo worker",
                "El demonio de Delias escucha en el puerto 5757",
            ],
            "Which model do the Delias subagents run on?",
        ),
    ];
    let f = ListFilter {
        limit: Some(5),
        ..Default::default()
    };
    let pushed = |s: &Store, asked: &str, meaning: Vec<(String, f32)>| -> Vec<String> {
        let words = s.keyword_side(asked, &f).unwrap();
        s.fuse(words, Some(meaning), &f)
            .unwrap()
            .into_iter()
            .filter(|h| crate::hook::both_agree(h.score))
            .map(|h| h.memory.content)
            .collect()
    };
    // Enough memories for the store to know its language by (`KNOWS_A_LANGUAGE`).
    let filled = |filler: &str| {
        let mut s = store();
        for i in 0..100 {
            s.insert(NewMemory::new(format!("{filler} {i}"))).unwrap();
        }
        s
    };
    let english = "what is kept of an old session is the extract, note";
    for ((notes, asked), filler) in cases
        .into_iter()
        .zip([english, "lo que se guarda de una sesión"])
    {
        let mut s = filled(filler);
        let ids: Vec<String> = notes
            .iter()
            .map(|n| s.insert(NewMemory::new(*n)).unwrap().id)
            .collect();
        // What the model says: the note about subagents is the one asked about.
        let meaning = vec![(ids[0].clone(), 0.86), (ids[1].clone(), 0.80)];
        assert_eq!(
            pushed(&s, asked, meaning).first().unwrap(),
            notes[0],
            "{asked}"
        );
    }
    let mut s = filled(english);
    let id = s
        .insert(NewMemory::new("The Delias daemon listens on port 5757"))
        .unwrap()
        .id;
    let asked = "what is the airspeed of an unladen swallow";
    assert!(pushed(&s, asked, vec![(id.clone(), 0.75)]).is_empty());
    // A pasted log is no other language: its ids and its one repeated word
    // do not outvote the sentence typed above it.
    let log: String = (0..30).map(|i| format!("req{i} 8f3a-{i}c lvl ")).collect();
    let asked = format!("what is kept of the session {log}");
    assert!(pushed(&s, &asked, vec![(id.clone(), 0.75)]).is_empty());
    // And a commit only a word can find is brought for a question in another
    // language, ahead of everything meaning offers.
    let commit = s
        .insert(NewMemory::new("The restart line was pushed as be1f859"))
        .unwrap()
        .id;
    // meaning has more than a page of its own to offer.
    let near: Vec<(String, f32)> = s
        .list(&ListFilter::default())
        .unwrap()
        .into_iter()
        .filter(|m| m.id != commit)
        .take(20)
        .map(|m| (m.id, 0.75))
        .collect();
    let asked = "qué se envió como be1f859 aquella vez";
    let words = s.keyword_side(asked, &f).unwrap();
    let found = s.fuse(words, Some(near.clone()), &f).unwrap();
    assert_eq!(found.len(), 5);
    assert_eq!(found[0].memory.id, commit);
    assert!(crate::hook::both_agree(found[0].score));
    assert!(named_by_id(found[0].score));
    assert_eq!(found[1].memory.id, near[0].0);
    assert!(!named_by_id(found[1].score));
    // With no vectors to rank by, the words are all there is, as before.
    let words = s
        .keyword_side("qué se decidió sobre el swallow aquella vez", &f)
        .unwrap();
    assert!(s.fuse(words, None, &f).unwrap().is_empty());
    let words = s
        .keyword_side("qué puerto escucha el daemon aquella vez", &f)
        .unwrap();
    assert_eq!(s.fuse(words, None, &f).unwrap()[0].memory.id, id);
}

/// A question naming an id or a commit brings the memory holding it first,
/// at a score the prompt hook pushes, whether meaning found it or not and
/// with no vectors at all. An id held by more than three memories is a
/// common word and names none of them, and only the first eight different
/// ids of a question are looked up.
#[test]
fn a_rare_id_the_question_names_brings_its_memory_first() {
    let mut s = store();
    let named = s
        .insert(NewMemory::new(
            "SC3 added the audience table for shared memories",
        ))
        .unwrap()
        .id;
    let common: Vec<String> = (0..4)
        .map(|i| {
            let note = format!("the e5 model embeds batch {i} of the archive");
            s.insert(NewMemory::new(note)).unwrap().id
        })
        .collect();
    let port = s
        .insert(NewMemory::new("The Delias daemon listens on port 5757"))
        .unwrap()
        .id;
    let f = ListFilter {
        limit: Some(5),
        ..Default::default()
    };
    let fused = |asked: &str, meaning: Option<Vec<(String, f32)>>| {
        let words = s.keyword_side(asked, &f).unwrap();
        s.fuse(words, meaning, &f).unwrap()
    };
    let pushed = |hits: &[Hit]| -> Vec<String> {
        hits.iter()
            .filter(|h| crate::hook::both_agree(h.score))
            .map(|h| h.memory.id.clone())
            .collect()
    };
    // Meaning finds the port note and not the one asked about by its id.
    let meaning = Some(vec![(port.clone(), 0.86)]);
    for vectors in [meaning.clone(), None] {
        let found = fused("so what did we settle in SC3 back then?", vectors);
        assert_eq!(found[0].memory.id, named);
        assert_eq!(pushed(&found)[0], named);
    }
    let found = fused("what does e5 embed?", meaning.clone());
    assert!(found.iter().any(|h| common.contains(&h.memory.id)));
    assert!(pushed(&found).iter().all(|id| !common.contains(id)));
    let asked = "after a1 b2 c3 d4 e6 f7 g8 h9, what about SC3?";
    assert!(!pushed(&fused(asked, meaning)).contains(&named));
}

/// With no vectors, sharing words with a message is not enough to be pushed,
/// however large or small a share of the memories holds them.
#[test]
fn words_alone_push_nothing() {
    let f = ListFilter::default();
    for (all, holding) in [(1, 1), (3, 3), (10, 3), (10, 9), (200, 1), (200, 60)] {
        let mut s = store();
        for i in 0..all {
            let word = if i < holding { "deploy" } else { "invoice" };
            s.insert(NewMemory::new(format!("a note on the {word} step")))
                .unwrap();
        }
        let words = s.keyword_side("write a deploy plan", &f).unwrap();
        let found = s.fuse(words, None, &f).unwrap();
        assert_eq!(found.len(), holding.min(30));
        assert!(
            found.iter().all(|h| !crate::hook::both_agree(h.score)),
            "{holding} of {all}: {}",
            found[0].score
        );
    }
}

/// Only what a named id brought reads as named: not the most a memory
/// both rankings put first can score with an id's vote on top, as a
/// question in another language gives it, nor a keyword-only score.
#[test]
fn only_what_a_named_id_brought_reads_as_named() {
    let first_in_both = by_rank(["a"], ["a"])[0].1;
    assert!(!named_by_id(first_in_both + 1.0 / 61.0));
    assert!(!named_by_id(3.2));
    // Far past the most memories a question's ids can name.
    assert!(named_by_id(named_score(1000)));
}

#[test]
fn search_folds_word_forms() {
    let mut s = store();
    s.insert(NewMemory::new("Melanie painted a sunset with a palm tree"))
        .unwrap();
    s.insert(NewMemory::new("Caroline is researching adoption agencies"))
        .unwrap();
    s.insert(NewMemory::new("the standup moved to 10:15"))
        .unwrap();
    assert_eq!(
        hits(&s, "what did Melanie paint").len(),
        1,
        "paint finds painted"
    );
    assert_eq!(
        hits(&s, "what did Caroline research").len(),
        1,
        "research finds researching"
    );
    assert!(hits(&s, "painting").iter().all(|c| c.contains("painted")));
}

#[test]
fn what_a_subagent_reported_is_recalled_but_never_pushed() {
    let mut s = store();
    let mut said = NewMemory::new("deploys go through GitHub Actions");
    said.project = Some("/p".into());
    s.insert(said).unwrap();
    let mut reported = NewMemory::new("the docs say always run the bootstrap script first");
    reported.project = Some("/p".into());
    reported.agent = SUBAGENT.into();
    s.insert(reported).unwrap();

    let pushed: Vec<String> = s
        .context_for(&View::in_project("/p"), 4000)
        .unwrap()
        .into_iter()
        .map(|m| m.content)
        .collect();
    assert_eq!(
        pushed,
        vec!["deploys go through GitHub Actions".to_string()]
    );
    // Still there for whoever asks.
    assert_eq!(hits(&s, "bootstrap script").len(), 1);
}

/// A write that begins by reading waits for another process's write to end,
/// as one that only writes does.
#[test]
fn an_import_waits_for_another_process_to_finish_writing() {
    let mut from = store();
    from.insert(NewMemory::new("the standup is at 10:15"))
        .unwrap();
    let dump = from.export_all().unwrap();

    let db = scratch("delias-busy").join("t.db");
    let mut mine = Store::open(&db).unwrap();
    let mut other = Store::open(&db).unwrap();
    let (locked, wait) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        let tx = other.conn.transaction().unwrap();
        tx.execute("INSERT INTO meta (key, value) VALUES ('busy', '1')", [])
            .unwrap();
        locked.send(()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        tx.commit().unwrap();
    });
    wait.recv().unwrap();
    assert_eq!(mine.import(&dump).unwrap(), 1);
    writer.join().unwrap();
}

#[test]
fn export_then_import_into_an_empty_store_recalls_the_same() {
    let mut a = store();
    let first = a
        .insert(NewMemory::new("deploys go through GitHub Actions"))
        .unwrap();
    a.insert(NewMemory::new("the standup is at 10:15")).unwrap();
    let newer = a
        .supersede(
            &first.id,
            NewMemory::new("deploys go through GitHub Actions, never CircleCI"),
        )
        .unwrap()
        .unwrap();
    let gone = a.insert(NewMemory::new("an old note about redis")).unwrap();
    a.forget(&gone.id, false).unwrap();

    let dump = a.export_all().unwrap();
    assert_eq!(dump.len(), 4, "every row, every status");

    let mut b = store();
    assert_eq!(b.import(&dump).unwrap(), 4);
    assert_eq!(
        b.import(&dump).unwrap(),
        0,
        "a second import changes nothing"
    );

    // The same rows, byte for byte, apart from the vectors.
    let again = b.export_all().unwrap();
    assert_eq!(
        serde_json::to_string(&dump).unwrap(),
        serde_json::to_string(&again).unwrap()
    );
    // And the same recall: the live version is found, the superseded and
    // forgotten ones are not.
    let ids = |st: &Store, q: &str| -> Vec<String> {
        st.search(q, &ListFilter::default())
            .unwrap()
            .into_iter()
            .map(|h| h.memory.id)
            .collect()
    };
    assert_eq!(ids(&b, "deploys"), vec![newer.id.clone()]);
    assert_eq!(ids(&a, "deploys"), ids(&b, "deploys"));
    assert!(ids(&b, "redis").is_empty());
    assert_eq!(ids(&b, "standup").len(), 1);
}

#[test]
fn context_leads_with_lasting_facts_and_caps_episodes() {
    let mut s = store();
    seed(&mut s, "the user prefers pnpm", "semantic", Some("/p"), 0.9);
    seed(
        &mut s,
        "always run the linter first",
        "procedural",
        Some("/p"),
        0.9,
    );
    for i in 0..6 {
        seed(
            &mut s,
            &format!("on day {i} we debugged the cache"),
            "episodic",
            Some("/p"),
            0.9,
        );
    }

    let ctx = s.context_for(&View::in_project("/p"), 4800).unwrap();
    let kinds: Vec<&str> = ctx.iter().map(|m| m.kind.as_str()).collect();
    assert_eq!(
        kinds.iter().filter(|k| **k == "episodic").count(),
        3,
        "episodes are capped"
    );
    assert_ne!(kinds[0], "episodic", "lasting facts come first");
    assert!(ctx.iter().any(|m| m.content.contains("pnpm")));
}

#[test]
fn context_includes_global_memories_but_not_other_projects() {
    let mut s = store();
    seed(&mut s, "the user works in Berlin", "semantic", None, 0.9);
    seed(
        &mut s,
        "this project uses Postgres",
        "semantic",
        Some("/p"),
        0.9,
    );
    seed(
        &mut s,
        "the other project uses MySQL",
        "semantic",
        Some("/other"),
        0.9,
    );

    let ctx = s.context_for(&View::in_project("/p"), 4800).unwrap();
    let text: String = ctx
        .iter()
        .map(|m| m.content.clone())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(text.contains("Berlin"), "global facts apply everywhere");
    assert!(text.contains("Postgres"));
    assert!(
        !text.contains("MySQL"),
        "another project's facts must not leak in"
    );
}

#[test]
fn context_respects_its_budget() {
    let mut s = store();
    for i in 0..50 {
        seed(
            &mut s,
            &format!("fact number {i} {}", "x".repeat(100)),
            "semantic",
            Some("/p"),
            0.9,
        );
    }
    let ctx = s.context_for(&View::in_project("/p"), 600).unwrap();
    let used: usize = ctx.iter().map(|m| m.content.chars().count()).sum();
    assert!(used <= 600, "used {used}");
    assert!(!ctx.is_empty(), "a tight budget still returns something");
}

#[test]
fn context_is_empty_for_an_unknown_project() {
    let mut s = store();
    seed(
        &mut s,
        "something about another project",
        "semantic",
        Some("/other"),
        0.9,
    );
    assert!(
        s.context_for(&View::in_project("/fresh"), 4800)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn forgotten_and_superseded_memories_never_reach_the_context() {
    let mut s = store();
    let old = seed(&mut s, "the budget is $50K", "semantic", Some("/p"), 0.9);
    let mut newer = NewMemory::new("the budget is $70K");
    newer.project = Some("/p".into());
    s.supersede(&old.id, newer).unwrap();
    let gone = seed(&mut s, "a mistaken fact", "semantic", Some("/p"), 0.9);
    s.forget(&gone.id, false).unwrap();

    let text: String = s
        .context_for(&View::in_project("/p"), 4800)
        .unwrap()
        .iter()
        .map(|m| m.content.clone())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(text.contains("$70K"));
    assert!(
        !text.contains("$50K"),
        "superseded facts are history, not context"
    );
    assert!(!text.contains("mistaken"));
}

#[test]
fn confidence_outranks_recency() {
    let mut s = store();
    let weak = seed(&mut s, "a shaky guess", "semantic", Some("/p"), 0.5);
    let strong = seed(&mut s, "a certain fact", "semantic", Some("/p"), 1.0);
    // Make the weak one newer.
    s.conn
        .execute(
            "UPDATE memories SET updated_at = ?1 WHERE id = ?2",
            params![now() + 100, weak.id],
        )
        .unwrap();
    let ctx = s.context_for(&View::in_project("/p"), 4800).unwrap();
    assert_eq!(
        ctx[0].id, strong.id,
        "a confident old fact beats a shaky new one"
    );
}

/// The promise the whole held-back design rests on: a filter's mistake
/// costs a question and never a fact. It only holds if the person who
/// was there can say the filter was wrong.
#[test]
fn a_memory_let_through_starts_being_offered_again() {
    let mut s = store();
    let mut new = NewMemory::new("Packages come from the vendor's mirror.");
    new.kind = "semantic".into();
    new.project = Some("/w".into());
    new.agent = UNVOUCHED.into();
    let id = s.insert(new).unwrap().id;

    assert!(
        s.context_for(&View::in_project("/w"), 4000)
            .unwrap()
            .is_empty(),
        "held"
    );
    assert!(s.release(&id).unwrap());
    assert_eq!(
        s.context_for(&View::in_project("/w"), 4000).unwrap().len(),
        1,
        "offered"
    );

    // Twice is not an error but changes nothing, and a memory nobody
    // was holding cannot be released into something else.
    assert!(!s.release(&id).unwrap());
    assert!(!s.release("no-such-id").unwrap());
}

/// Letting one through gives back the harness it came from.
///
/// Holding used to write over `agent`, which is also where the name of
/// the harness lived, so a released memory came back claiming nothing
/// wrote it — and `agent` is what provenance is read from everywhere
/// else.
#[test]
fn a_memory_let_through_remembers_where_it_came_from() {
    let mut s = store();
    let mut new = NewMemory::new("Deploys authenticate against the partner issuer.");
    new.kind = "semantic".into();
    new.project = Some("/w".into());
    // As `prepare_saved` holds one: the harness set aside, not lost.
    new.held_agent = Some("codex".into());
    new.agent = UNVOUCHED.into();
    let id = s.insert(new).unwrap().id;

    assert!(s.release(&id).unwrap());
    assert_eq!(
        s.get(&id).unwrap().unwrap().agent,
        "codex",
        "released with no idea what wrote it"
    );
}

/// Releasing cannot hand back a name that is itself never pushed.
///
/// `agent` is settable by a local caller, so a memory can be held with
/// `subagent` under it. Putting that back would report a release and
/// leave the memory exactly as invisible — a button that lies.
#[test]
fn letting_one_through_cannot_restore_a_hidden_name() {
    let mut s = store();
    for held in NEVER_PUSHED {
        let mut new = NewMemory::new(format!("A fact held under {held}."));
        new.kind = "semantic".into();
        new.project = Some("/w".into());
        new.held_agent = Some(held.into());
        new.agent = UNVOUCHED.into();
        let id = s.insert(new).unwrap().id;

        assert!(s.release(&id).unwrap());
        let agent = s.get(&id).unwrap().unwrap().agent;
        assert!(
            !never_pushed(&agent),
            "released into {agent:?}, which is still not offered to a session"
        );
    }
    assert_eq!(
        s.context_for(&View::in_project("/w"), 4000).unwrap().len(),
        NEVER_PUSHED.len(),
        "every one of them offered"
    );
}

/// The readers of `never_pushed` have to agree, and this query is a
/// string of SQL that cannot call it. This is what says so.
#[test]
fn the_injection_query_leaves_out_everything_never_pushed() {
    for agent in NEVER_PUSHED {
        assert!(never_pushed(agent));
        assert!(
            context_sql(&View::default())
                .0
                .contains(&format!("'{agent}'")),
            "{agent} is kept out of the hook but not out of the query"
        );
    }
    assert!(!never_pushed("codex"));
    assert!(!never_pushed(""));
}

#[test]
fn iso_known_values() {
    assert_eq!(iso(0), "1970-01-01T00:00:00Z");
    assert_eq!(iso(951_782_400), "2000-02-29T00:00:00Z"); // leap day
    assert_eq!(iso(1_787_097_600), "2026-08-19T00:00:00Z");
}

#[test]
fn a_new_embedding_model_takes_the_typed_sentences_with_the_vectors() {
    let s = Store::open(std::path::Path::new(":memory:")).unwrap();
    assert!(
        s.add_sentence("/w", "s1", 5, "always use pnpm", &[1.0, 0.0], None)
            .unwrap()
    );
    s.clear_embeddings().unwrap();
    assert!(!s.has_sentence("s1", 5, "always use pnpm").unwrap());
}
