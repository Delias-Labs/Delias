//! Replays a directory of real Claude Code transcripts through the product's
//! re-telling code, in the order the lines were typed, and reports what it
//! pins. Read-only on the transcripts; writes a scratch store and a report.
//!
//! Not part of the normal run — it needs transcripts, the local model and,
//! for the filtered arm, a decision-model key:
//!
//! ```text
//! RM1_TRANSCRIPTS=<dir of *.jsonl>[:<another dir>...] RM1_OUT=<dir> \
//!   [RM1_SESSIONSTARTS=<scan.json>] [RM1_KEY_FILE=<.env holding TYPESAFE_API_KEY>] \
//!   [RM1_UNTIL=<unix seconds>] [RM1_EMBED_CACHE=<file>] [RM1_DUMP=1] [RM1_PROBE=<file>] \
//!   cargo test --release --test retell_replay -- --ignored --nocapture
//! ```
//!
//! `RM1_UNTIL` drops lines typed after it, so two runs read the same corpus
//! while the transcripts grow. `RM1_EMBED_CACHE` keeps vectors between runs.
//! `RM1_DUMP` writes every offered sentence with its vector to `said.jsonl`
//! and stops before the replay. `RM1_PROBE` names a file of lines, each put
//! through the filter as a lone sentence; the answers go to `probe.jsonl`.
//! The final pins, each with the earlier sentence it repeated, go to
//! `<mode>.pins.jsonl`.

use delias::llm::{AnyEmbedder, Voucher};
use delias::retell::{Said, Seen};
use delias::store::{RETOLD, RETOLD_CANDIDATE, Store};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Read, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Forwards to the decision model and counts what it answered.
struct Counted {
    inner: Box<dyn Voucher>,
    calls: AtomicUsize,
    errors: AtomicUsize,
    unreadable: AtomicUsize,
}

impl Voucher for Counted {
    fn vouches(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Option<bool>> {
        Ok(None)
    }
    fn standing_rule(&self, p: &str, o: &str, m: &str, c: &str) -> anyhow::Result<Option<bool>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let r = self.inner.standing_rule(p, o, m, c);
        match &r {
            Err(_) => self.errors.fetch_add(1, Ordering::SeqCst),
            Ok(None) => self.unreadable.fetch_add(1, Ordering::SeqCst),
            Ok(Some(_)) => 0,
        };
        r
    }
    fn describe(&self) -> String {
        self.inner.describe()
    }
}

/// "2026-10-27T16:14:39.838Z" → unix seconds.
fn unix(ts: &str) -> f64 {
    let n = |a: usize, b: usize| ts[a..b].parse::<i64>().unwrap();
    let (y, m, d) = (n(0, 4), n(5, 7), n(8, 10));
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let secs: f64 = ts[17..ts.len() - 1].parse().unwrap();
    (days * 86_400 + n(11, 13) * 3600 + n(14, 16) * 60) as f64 + secs
}

/// Vectors by text, kept in a file between runs: `u32` length, the text, `u32`
/// dimensions, then the vector, all little-endian.
struct Cache {
    file: Option<std::fs::File>,
    known: HashMap<String, Vec<f32>>,
}

impl Cache {
    fn open(path: Option<String>) -> Self {
        let mut known = HashMap::new();
        let Some(path) = path else {
            return Self { file: None, known };
        };
        if let Ok(mut f) = std::fs::File::open(&path) {
            let mut buf = Vec::new();
            f.read_to_end(&mut buf).unwrap();
            let mut at = 0;
            while at + 4 <= buf.len() {
                let n = u32::from_le_bytes(buf[at..at + 4].try_into().unwrap()) as usize;
                let text = String::from_utf8(buf[at + 4..at + 4 + n].to_vec()).unwrap();
                at += 4 + n;
                let dims = u32::from_le_bytes(buf[at..at + 4].try_into().unwrap()) as usize;
                at += 4;
                let v = buf[at..at + 4 * dims]
                    .chunks(4)
                    .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
                    .collect();
                at += 4 * dims;
                known.insert(text, v);
            }
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        Self {
            file: Some(file),
            known,
        }
    }

    fn embed(&mut self, embedder: &AnyEmbedder, texts: &[String]) -> Vec<Vec<f32>> {
        let missing: Vec<String> = texts
            .iter()
            .filter(|t| !self.known.contains_key(*t))
            .cloned()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        for chunk in missing.chunks(64) {
            for (t, v) in chunk.iter().zip(embedder.embed(chunk).unwrap()) {
                if let Some(f) = self.file.as_mut() {
                    let mut rec = (t.len() as u32).to_le_bytes().to_vec();
                    rec.extend(t.as_bytes());
                    rec.extend((v.len() as u32).to_le_bytes());
                    v.iter().for_each(|x| rec.extend(x.to_le_bytes()));
                    f.write_all(&rec).unwrap();
                }
                self.known.insert(t.clone(), v);
            }
        }
        texts.iter().map(|t| self.known[t].clone()).collect()
    }
}

fn shown(store: &Mutex<Store>, agent: &str) -> (usize, usize) {
    let rules = store.lock().unwrap().rules(&Default::default()).unwrap();
    let pins: Vec<_> = rules.iter().filter(|m| m.agent == agent).collect();
    (
        pins.len(),
        pins.iter().map(|m| m.content.chars().count() + 3).sum(),
    )
}

#[test]
#[ignore]
fn replay_transcripts() {
    let dirs = std::env::var("RM1_TRANSCRIPTS").expect("RM1_TRANSCRIPTS");
    let out = std::path::PathBuf::from(std::env::var("RM1_OUT").expect("RM1_OUT"));
    std::fs::create_dir_all(&out).unwrap();
    let t0 = std::time::Instant::now();

    // Every typed sentence, in the order it was typed. A fork's copy of its
    // parent's history is read once, as the watcher steps over it.
    let mut files: Vec<_> = dirs
        .split(':')
        .flat_map(|d| std::fs::read_dir(d).unwrap())
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect();
    files.sort();
    let until: i64 = std::env::var("RM1_UNTIL").map_or(i64::MAX, |u| u.parse().unwrap());
    let (mut said, mut uuids, mut typed): (Vec<(i64, usize, Said)>, HashSet<String>, usize) =
        (Vec::new(), HashSet::new(), 0);
    for path in &files {
        let mut reader = std::io::BufReader::new(std::fs::File::open(path).unwrap());
        let (mut at, mut line) = (0u64, Vec::new());
        loop {
            line.clear();
            let n = reader.read_until(b'\n', &mut line).unwrap();
            if n == 0 || !line.ends_with(b"\n") {
                break;
            }
            if let Ok(s) = std::str::from_utf8(&line)
                && let Some(e) = delias::transcript::parse_line(s.trim_end())
                && uuids.insert(e.uuid.clone())
            {
                let s =
                    delias::retell::said_in(&e, &path.to_string_lossy(), at, &Default::default());
                typed += usize::from(e.role == delias::transcript::Role::User && !s.is_empty());
                for x in s.into_iter().filter(|x| x.said_at <= until) {
                    said.push((x.said_at, said.len(), x));
                }
            }
            at += n as u64;
        }
    }
    said.sort_by_key(|(t, k, _)| (*t, *k));
    let read_s = t0.elapsed().as_secs_f64();

    let home = delias::config::Config::load().home;
    // SAFETY: set before any thread of this test starts a worker.
    unsafe { std::env::set_var("DELIAS_WORKER_EXE", env!("CARGO_BIN_EXE_delias")) };
    let embedder = AnyEmbedder::Local(Box::new(
        delias::local_embed::LocalEmbedder::load(&home).expect("the local model"),
    ));
    let cache = RefCell::new(Cache::open(std::env::var("RM1_EMBED_CACHE").ok()));
    // The vector observe embeds: the sentence cut where it cuts it.
    let cut = |t: &str| t.chars().take(1900).collect::<String>();
    let vectors = |t: &[String]| cache.borrow_mut().embed(&embedder, t);
    let line = |v: serde_json::Value| format!("{v}\n");
    let embed = |t: &[String]| Ok(vectors(t));
    let gate = delias::retell::Gate::new(&embed).unwrap();

    if let Ok(probe) = std::env::var("RM1_PROBE") {
        let mut out_file = std::fs::File::create(out.join("probe.jsonl")).unwrap();
        for text in std::fs::read_to_string(probe).unwrap().lines() {
            let v = vectors(&[cut(text)]).remove(0);
            let kept = !delias::retell::sentences(text).is_empty() && gate.admits(&v);
            out_file
                .write_all(line(serde_json::json!({"text": text, "kept": kept, "v": v})).as_bytes())
                .unwrap();
        }
        return;
    }
    if std::env::var("RM1_DUMP").is_ok() {
        let texts: Vec<String> = said.iter().map(|x| cut(&x.2.text)).collect();
        let vs = vectors(&texts);
        let mut out_file = std::fs::File::create(out.join("said.jsonl")).unwrap();
        for ((_, _, x), v) in said.iter().zip(vs) {
            let row = serde_json::json!({"project": x.project, "session": x.session,
                "said_at": x.said_at, "text": x.text, "source_ref": x.source_ref, "v": v});
            out_file.write_all(line(row).as_bytes()).unwrap();
        }
        println!(
            "dumped {} sentences in {:.0} s",
            said.len(),
            t0.elapsed().as_secs_f64()
        );
        return;
    }
    let decider = std::env::var("RM1_KEY_FILE").ok().map(|f| {
        let key = std::fs::read_to_string(f)
            .unwrap()
            .lines()
            .find_map(|l| l.strip_prefix("TYPESAFE_API_KEY=").map(str::to_string))
            .expect("TYPESAFE_API_KEY in the key file");
        let key = key.trim().trim_matches(['"', '\'']).to_string();
        Counted {
            inner: Box::new(delias::llm::TypedVoucher::new(
                key,
                "jev-latest".into(),
                std::time::Duration::from_secs(60),
            )),
            calls: AtomicUsize::new(0),
            errors: AtomicUsize::new(0),
            unreadable: AtomicUsize::new(0),
        }
    });
    let mode = if decider.is_some() {
        "keyed"
    } else {
        "keyless"
    };
    let shown_agent = if decider.is_some() {
        RETOLD
    } else {
        RETOLD_CANDIDATE
    };

    let mut starts: Vec<f64> = std::env::var("RM1_SESSIONSTARTS")
        .ok()
        .map(|p| {
            let v: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
            v["sessionstarts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| unix(s["ts"].as_str().unwrap()))
                .collect()
        })
        .unwrap_or_default();
    starts.sort_by(f64::total_cmp);

    let db = out.join(format!("{mode}.db"));
    for ext in ["", "-wal", "-shm"] {
        std::fs::remove_file(format!("{}{ext}", db.display())).ok();
    }
    // The key in a file beside the store: a replay never reaches the Keychain.
    let key = delias::encrypt::Place::File(out.join(format!("{mode}.key")));
    let store = Store::open_keyed(&db, &key).unwrap();
    // The replayed sessions are older than this store, and are not history.
    store.meta_set("history_at", "0").unwrap();
    let store = Mutex::new(store);
    let (mut seen, mut sizes, mut next) = (Vec::new(), Vec::new(), 0usize);
    let mut k = 0;
    while k < said.len() {
        // One message at a time, in the order they were typed.
        let r = &said[k].2.source_ref;
        let end = k + said[k..]
            .iter()
            .take_while(|x| &x.2.source_ref == r)
            .count();
        let t = said[k].0 as f64;
        while next < starts.len() && starts[next] <= t {
            sizes.push(shown(&store, shown_agent).1);
            next += 1;
        }
        let batch: Vec<Said> = said[k..end].iter().map(|x| x.2.clone()).collect();
        seen.extend(
            delias::retell::observe(
                &store,
                &embed,
                &gate,
                decider.as_ref().map(|d| d as &dyn Voucher),
                &batch,
            )
            .unwrap(),
        );
        k = end;
    }
    while next < starts.len() {
        sizes.push(shown(&store, shown_agent).1);
        next += 1;
    }

    let retold: Vec<_> = seen
        .iter()
        .filter_map(|s| match s {
            Seen::Retold {
                asked,
                active,
                merged,
                covered,
            } => Some((*asked, *active, *merged, *covered)),
            _ => None,
        })
        .collect();
    let (pins, pin_chars) = shown(&store, RETOLD);
    let (candidates, candidate_chars) = shown(&store, RETOLD_CANDIDATE);
    let mut sorted = sizes.clone();
    sorted.sort();
    let pct = |p: f64| {
        sorted
            .get(((sorted.len() as f64 - 1.0) * p).round() as usize)
            .copied()
    };
    let median = if sorted.is_empty() {
        None
    } else if sorted.len() % 2 == 1 {
        Some(sorted[sorted.len() / 2] as f64)
    } else {
        Some((sorted[sorted.len() / 2 - 1] + sorted[sorted.len() / 2]) as f64 / 2.0)
    };
    let report = serde_json::json!({
        "mode": mode,
        "files": files.len(),
        "typed_turns_with_a_kept_sentence": typed,
        "sentences_offered": said.len(),
        "kept": seen.iter().filter(|s| **s == Seen::New).count() + retold.len(),
        "again": seen.iter().filter(|s| **s == Seen::Again).count(),
        "not_a_rule": seen.iter().filter(|s| **s == Seen::NotARule).count(),
        "retold": retold.len(),
        "asked": retold.iter().filter(|r| r.0).count(),
        "admitted": retold.iter().filter(|r| r.1).count(),
        "covered": retold.iter().filter(|r| r.3).count(),
        "merges": retold.iter().map(|r| r.2).sum::<usize>(),
        "final": {"pins": pins, "pin_chars": pin_chars,
                  "candidates": candidates, "candidate_chars": candidate_chars},
        "sessionstarts": {"n": sizes.len(), "chars_median": median,
                          "chars_p90": pct(0.9), "chars_max": sorted.last()},
        "decision_model": decider.as_ref().map(|d| serde_json::json!({
            "calls": d.calls.load(Ordering::SeqCst),
            "errors": d.errors.load(Ordering::SeqCst),
            "unreadable": d.unreadable.load(Ordering::SeqCst),
            "input_tokens": delias::llm::RULE_TOKENS.load(Ordering::SeqCst),
        })),
        "seconds": {"read": read_s, "total": t0.elapsed().as_secs_f64()},
    });
    // Every final pin, with the earlier sentence it repeated.
    let mut pins_file = std::fs::File::create(out.join(format!("{mode}.pins.jsonl"))).unwrap();
    let st = store.lock().unwrap();
    for m in st.rules(&Default::default()).unwrap() {
        let v = vectors(&[cut(&m.content)]).remove(0);
        let (project, session) = (m.project.clone().unwrap(), m.session_id.clone().unwrap());
        let earlier = st
            .said_before(&project, &session, m.said_at.unwrap(), &v, 0.88, 2 * 3600)
            .unwrap();
        let row = serde_json::json!({"id": m.id, "agent": m.agent, "text": m.content,
            "said_at": m.said_at, "session": session, "project": project,
            "source_ref": m.source_ref, "match": earlier.map(|e| e.text)});
        pins_file.write_all(line(row).as_bytes()).unwrap();
    }
    drop(st);
    let text = serde_json::to_string_pretty(&report).unwrap();
    std::fs::write(out.join(format!("{mode}.json")), &text).unwrap();
    println!("{text}");
}
