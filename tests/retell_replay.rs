//! Replays a directory of real Claude Code transcripts through the product's
//! re-telling code, in the order the lines were typed, and reports what it
//! pins. Read-only on the transcripts; writes a scratch store and a report.
//!
//! Not part of the normal run — it needs transcripts, the local model and,
//! for the filtered arm, a decision-model key:
//!
//! ```text
//! RM1_TRANSCRIPTS=<dir of *.jsonl> RM1_OUT=<dir> [RM1_SESSIONSTARTS=<scan.json>] \
//!   [RM1_KEY_FILE=<.env holding TYPESAFE_API_KEY>] \
//!   cargo test --release --test retell_replay -- --ignored --nocapture
//! ```

use delias::llm::{AnyEmbedder, Voucher};
use delias::retell::{Said, Seen};
use delias::store::{RETOLD, RETOLD_CANDIDATE, Store};
use std::collections::HashSet;
use std::io::BufRead;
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
    fn standing_rule(&self, p: &str, o: &str, c: &str) -> anyhow::Result<Option<bool>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let r = self.inner.standing_rule(p, o, c);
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
    let dir = std::path::PathBuf::from(std::env::var("RM1_TRANSCRIPTS").expect("RM1_TRANSCRIPTS"));
    let out = std::path::PathBuf::from(std::env::var("RM1_OUT").expect("RM1_OUT"));
    std::fs::create_dir_all(&out).unwrap();
    let t0 = std::time::Instant::now();

    // Every typed sentence, in the order it was typed. A fork's copy of its
    // parent's history is read once, as the watcher steps over it.
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect();
    files.sort();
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
                let s = delias::retell::said_in(&e, &path.to_string_lossy(), at);
                typed += usize::from(e.role == delias::transcript::Role::User && !s.is_empty());
                for x in s {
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
    let store = Mutex::new(Store::open_keyed(&db, &key).unwrap());
    let embed = |t: &[String]| embedder.embed(t);
    let (mut seen, mut sizes, mut next) = (Vec::new(), Vec::new(), 0usize);
    let mut k = 0;
    while k < said.len() {
        // One message at a time, as the watcher hands them over.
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
    let text = serde_json::to_string_pretty(&report).unwrap();
    std::fs::write(out.join(format!("{mode}.json")), &text).unwrap();
    println!("{text}");
}
