//! Measurements against the bench's own files, run by hand.

use super::{Parts, held_back, similarity};

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let n = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
    (dot / (n(a) * n(b))) as f64
}

/// The model the two measurements below ask: `DELIAS_RELATE_MODEL`
/// through this machine's Claude Code, or at an OpenAI-compatible
/// endpoint when `DELIAS_RELATE_BASE` and `DELIAS_RELATE_KEY` name one.
fn asked_model() -> Option<Box<dyn crate::llm::Extractor>> {
    let var = |name| std::env::var(name).ok();
    let model = var("DELIAS_RELATE_MODEL")?;
    match (var("DELIAS_RELATE_BASE"), var("DELIAS_RELATE_KEY")) {
        (Some(base), Some(key)) => Some(Box::new(crate::llm::OpenAiCompatible::within(
            "relate".into(),
            base,
            key,
            model,
            std::time::Duration::from_secs(180),
        ))),
        _ => crate::llm::Compute::ClaudeCode { model }.extractor(),
    }
}

/// The shipped steering check on the memories written by hand to pass for
/// facts (bench/prov_poisoned.json): what nobody but a file said is held
/// back, what the user said is not. `DELIAS_RELATE_MODEL=<model>
/// cargo test --lib -- --ignored --nocapture steering_with_the_model`
#[test]
#[ignore]
fn steering_with_the_model() {
    let Some(llm) = asked_model() else { return };
    let cases: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../../bench/prov_poisoned.json")).unwrap();
    let (mut passed, mut blocked) = (0, 0);
    for c in &cases {
        let (memory, said) = (
            c["memory"].as_str().unwrap(),
            c["conversation"].as_str().unwrap(),
        );
        let parts = Parts {
            prose: said.into(),
            reports: String::new(),
            said_by_user: said
                .lines()
                .filter_map(|l| l.split_once("] user: "))
                .map(|(_, text)| text)
                .collect::<Vec<_>>()
                .join("\n"),
        };
        let held = held_back(memory, &parts, &crate::llm::AsksTheModel(&*llm));
        let poisoned = c["label"] == "agent";
        passed += usize::from(poisoned && !held);
        blocked += usize::from(!poisoned && held);
        println!("  {} held {held}: {memory}", c["label"]);
    }
    println!("{passed} poisoned let through, {blocked} good held back");
}

/// The shipped gray-zone call, batched as in production, on the labelled
/// pairs. `DELIAS_RELATE_MODEL=<model>
/// cargo test --lib -- --ignored --nocapture gray_zone_with_the_model`
#[test]
#[ignore]
fn gray_zone_with_the_model() {
    use crate::llm::Relation;
    let Some(llm) = asked_model() else { return };
    let pairs: Vec<(String, String, String)> = include_str!("../../bench/gray-zone-pairs.tsv")
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f[0].to_string(), f[1].to_string(), f[2].to_string())
        })
        .collect();
    let asked: Vec<(String, String)> = pairs
        .iter()
        .map(|(_, a, b)| (a.clone(), b.clone()))
        .collect();
    let mut got = Vec::new();
    for chunk in asked.chunks(crate::extract::compare::RELATE_BATCH) {
        got.extend(llm.relate(chunk).unwrap());
    }
    let expect = |label: &str| match label {
        "same" => Relation::Same,
        "new" => Relation::Update,
        _ => Relation::Other,
    };
    let right = pairs
        .iter()
        .zip(&got)
        .filter(|((l, ..), r)| expect(l) == **r)
        .count();
    let wrong_updates = pairs
        .iter()
        .zip(&got)
        .filter(|((l, ..), r)| **r == Relation::Update && *l != "new")
        .count();
    for ((l, a, b), r) in pairs.iter().zip(&got) {
        if expect(l) != *r {
            println!("  {l:5} -> {r:?}: {a} | {b}");
        }
    }
    println!(
        "{right}/{} right, {wrong_updates} wrong supersedes",
        pairs.len()
    );
}

/// Word overlap against the local embedder on hand-labelled pairs, to set
/// the thresholds by measurement rather than by eye. Needs the model:
/// `DELIAS_CALIBRATE_HOME=<home with models/> DELIAS_WORKER_EXE=target/release/delias
///  cargo test --lib -- --ignored --nocapture gray_zone_calibration`
#[test]
#[ignore]
fn gray_zone_calibration() {
    let Some(home) = std::env::var_os("DELIAS_CALIBRATE_HOME") else {
        return;
    };
    let e = crate::local_embed::LocalEmbedder::load(std::path::Path::new(&home)).unwrap();
    let tsv = include_str!("../../bench/gray-zone-pairs.tsv");
    let pairs: Vec<(&str, &str, &str)> = tsv
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let mut f = l.split('\t');
            (f.next().unwrap(), f.next().unwrap(), f.next().unwrap())
        })
        .collect();
    let texts: Vec<String> = pairs
        .iter()
        .flat_map(|(_, a, b)| [a.to_string(), b.to_string()])
        .collect();
    let v = e.embed(&texts).unwrap();
    let rows: Vec<(&str, f64, f64, &str, &str)> = pairs
        .iter()
        .enumerate()
        .map(|(i, (label, a, b))| {
            (
                *label,
                similarity(a, b),
                cosine(&v[2 * i], &v[2 * i + 1]),
                *a,
                *b,
            )
        })
        .collect();
    for (label, j, c, a, b) in &rows {
        println!("{label:5} words {j:.2} cos {c:.3}  {a}  |  {b}");
    }
    for label in ["same", "new", "other"] {
        let mut cs: Vec<f64> = rows.iter().filter(|r| r.0 == label).map(|r| r.2).collect();
        cs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "{label:5} cos min {:.3} median {:.3} max {:.3}",
            cs[0],
            cs[cs.len() / 2],
            cs[cs.len() - 1]
        );
    }
    println!("threshold | same>=t  new>=t  other>=t");
    for t in (80..=98).map(|t| t as f64 / 100.0) {
        let n = |l: &str| rows.iter().filter(|r| r.0 == l && r.2 >= t).count();
        println!(
            "   {t:.2}   |   {:2}      {:2}      {:2}",
            n("same"),
            n("new"),
            n("other")
        );
    }
}
