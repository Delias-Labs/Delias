mod places;
mod scopes;
mod sessions;

use super::schema::MIGRATIONS;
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

/// A filtered recall ranks only the best matches first and widens when
/// the filter lets too few of them through: a project's memory ranked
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
/// moved back belongs to one again; history rows are not moved.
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

/// A memory from before `said_at` existed — or imported from an old
/// export — has it NULL, and search must still work on it.
/// A fact with two earlier versions — one it replaced, one said earlier
/// and distilled later — is one history: shown whole, forgotten whole.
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

/// A copy of the store a v14 binary wrote, taken to `version` by hand.
fn old_store(dir: &str, version: usize) -> (std::path::PathBuf, Connection) {
    let path = scratch(dir).join("t.db");
    let old = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v14/delias.db");
    std::fs::copy(old, &path).unwrap();
    let place = crate::encrypt::Place::for_store(&path).unwrap();
    let conn = crate::encrypt::connect(&path, &place).unwrap();
    conn.pragma_update(None, "journal_mode", "WAL").unwrap();
    take_steps(&conn, 14, version);
    (path, conn)
}

/// Schema steps after `from` up to `to`, as another process takes them;
/// v17 is left out, a redaction these stores have nothing for.
fn take_steps(conn: &Connection, from: usize, to: usize) {
    for (i, sql) in MIGRATIONS.iter().enumerate().take(to).skip(from) {
        if i + 1 != 17 {
            conn.execute_batch(sql).unwrap();
        }
    }
    conn.pragma_update(None, "user_version", to as i64).unwrap();
}

fn opens_whole(path: &Path) {
    let mut s = Store::open(path).unwrap();
    assert_eq!(s.export_all().unwrap().len(), 19);
    let added = s.insert(NewMemory::new("saved after the upgrade")).unwrap();
    assert!(s.share(&added.id, "team:core").is_ok());
    assert_eq!(hits(&s, "upgrade").len(), 1);
    assert_eq!(s.fts_drift().unwrap().0, s.fts_drift().unwrap().1);
}

/// A second process that finds the store old while the first, of this
/// version or a newer one, is upgrading it waits, finds it done and opens
/// it, and so does everything after.
#[test]
fn a_store_two_processes_upgrade_at_once_opens_in_both_and_ever_after() {
    let ours = MIGRATIONS.len() as i64;
    for reached in [ours, ours + 1] {
        let (path, first) = old_store(&format!("delias-race-{reached}"), 16);
        first.execute_batch("BEGIN IMMEDIATE").unwrap();
        std::thread::scope(|s| {
            let second = s.spawn(|| Store::open(&path).map(drop));
            std::thread::sleep(std::time::Duration::from_millis(500));
            assert!(!second.is_finished(), "did not wait for the upgrade");
            take_steps(&first, 16, MIGRATIONS.len());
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

/// What a version that upgraded a store twice at once left: everything in
/// the file, under the number of a step that can be taken again.
#[test]
fn a_store_whose_version_fell_behind_what_it_holds_opens_again() {
    for behind in [6, 10, 11, 17] {
        let (path, conn) = old_store(&format!("delias-behind-{behind}"), MIGRATIONS.len());
        conn.pragma_update(None, "user_version", behind).unwrap();
        drop(conn);
        opens_whole(&path);
    }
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

/// A store written before keys were redacted loses them on upgrade, in
/// every version of every memory, and its search index follows.
#[test]
fn upgrading_redacts_keys_stored_before() {
    let key = fake_key();
    let dir = scratch("delias-v17");
    let path = dir.join("t.db");
    let (current, old) = {
        let mut s = Store::open(&path).unwrap();
        let first = s.insert(NewMemory::new("deploys read a key")).unwrap();
        let current = s
            .supersede(&first.id, NewMemory::new("deploys read another key"))
            .unwrap()
            .unwrap();
        // As large as the vector a real embedder gives.
        let vector: Vec<f32> = (0..crate::llm::EMBED_DIMS).map(|i| i as f32).collect();
        s.set_embedding(&current.id, &vector).unwrap();
        // Written the way a v16 binary wrote them: the key in the row and
        // in the index.
        let rowid: i64 = s
            .conn
            .query_row(
                "SELECT rowid FROM memories WHERE id=?1",
                [&current.id],
                |r| r.get(0),
            )
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO memories_fts(memories_fts, rowid, content, subject) \
                 VALUES ('delete', ?1, 'deploys read another key', NULL)",
                [rowid],
            )
            .unwrap();
        let text = format!("deploys read {key} from CI");
        s.conn
            .execute(
                "UPDATE memories SET content=?1, subject=?2 WHERE id=?3",
                params![text, format!("ci {key}"), current.id],
            )
            .unwrap();
        fts_add(&s.conn, rowid, &text, Some(&format!("ci {key}"))).unwrap();
        // Embedded after it was written, as a v16 daemon did.
        s.set_embedding(&current.id, &vector).unwrap();
        s.conn
            .execute(
                "UPDATE memories SET content=?1 WHERE id=?2",
                params![format!("deploys once read {key}"), first.id],
            )
            .unwrap();
        for text in [format!("always use {key}"), "always use pnpm".to_string()] {
            s.conn
                .execute(
                    "INSERT INTO user_sentences (project, session, said_at, text, vector) \
                     VALUES ('p', 's', 1, ?1, x'00')",
                    [text],
                )
                .unwrap();
        }
        s.conn.execute("DROP INDEX idx_mem_pins", []).unwrap();
        s.conn.execute("DROP TABLE memory_audience", []).unwrap();
        s.conn
            .execute_batch("DROP TABLE passages_fts; DROP TABLE passages;")
            .unwrap();
        s.conn.execute("PRAGMA user_version = 16", []).unwrap();
        (current.id, first.id)
    };
    let s = Store::open(&path).unwrap();
    let current = s.get(&current).unwrap().unwrap();
    assert_eq!(
        current.content,
        "deploys read [redacted anthropic-key] from CI"
    );
    assert_eq!(
        current.subject.as_deref(),
        Some("ci [redacted anthropic-key]")
    );
    assert_eq!(current.embedded, 0, "its vector was of the old text");
    assert_eq!(
        s.get(&old).unwrap().unwrap().content,
        "deploys once read [redacted anthropic-key]"
    );
    assert!(nowhere(&s, &key));
    assert_eq!(hits(&s, "redacted"), vec![current.content.clone()]);
    assert_eq!(s.fts_drift().unwrap(), (1, 1));
    let kept: Vec<String> = s
        .conn
        .prepare("SELECT text FROM user_sentences")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(kept, vec!["always use pnpm".to_string()]);
}

fn seed(s: &mut Store, content: &str, kind: &str, project: Option<&str>, conf: f64) -> Memory {
    let mut n = NewMemory::new(content);
    n.kind = kind.into();
    n.project = project.map(str::to_string);
    n.confidence = conf;
    n.source = "extraction".into();
    s.insert(n).unwrap()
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

/// The two readers of `never_pushed` have to agree, and one of them is
/// a string of SQL that cannot call it. This is what says so.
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

/// A job an older version handed to a provider's batch is extracted by
/// this one: nothing collects batches any more, and left as it was the
/// stretch it names would never be read.
#[test]
fn a_job_an_older_version_left_in_a_batch_goes_back_to_the_queue() {
    let dir = scratch("delias-batched");
    let db = dir.join("t.db");
    {
        let s = Store::open(&db).unwrap();
        s.enqueue("extract", &serde_json::json!({"path": "t.jsonl"}))
            .unwrap();
        s.claim_job("extract").unwrap().unwrap();
        s.conn
            .execute(
                "UPDATE jobs SET status='batched', batch_ref='msgbatch_1'",
                [],
            )
            .unwrap();
    }
    let s = Store::open(&db).unwrap();
    let job = s.claim_job("extract").unwrap().expect("back in the queue");
    assert_eq!(job.attempts, 1, "the try spent on the batch was given back");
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
