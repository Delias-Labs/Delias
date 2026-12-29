//! A SentencePiece Unigram tokenizer that fits in memory.
//!
//! The `tokenizers` crate does this job correctly and takes 430 MB resident
//! to do it: its Unigram model is a byte trie with a hash map in every node,
//! and multilingual-e5-small's vocabulary is 250,000 pieces across a hundred
//! scripts — millions of nodes. The model itself, once its vocabulary is read
//! from disk on demand, is 80 MB. A tokenizer five times the size of the
//! model was the whole footprint.
//!
//! This is the same algorithm over one hash map: normalise (SentencePiece's
//! precompiled charsmap, which is a crate of its own), split on spaces the
//! way Metaspace does, then the best segmentation of each word by Viterbi
//! over every vocabulary piece that is a prefix of what remains. Roughly
//! 20 MB. It is held to the reference implementation by a test that runs
//! both over the same corpus and requires identical ids.

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::Path;

/// SentencePiece's penalty for an unknown character, below the lowest
/// vocabulary score.
const UNK_PENALTY: f32 = 10.0;
const SPACE: char = '▁';

pub struct Spm {
    pieces: HashMap<Vec<u8>, (u32, f32)>,
    /// Longest piece in bytes: bounds the prefix search at each position.
    max_piece: usize,
    min_score: f32,
    unk_id: u32,
    bos_id: u32,
    eos_id: u32,
    normaliser: spm_precompiled::Precompiled,
}

impl Spm {
    /// From the compact files `convert` writes beside the model.
    pub fn load(dir: &Path) -> Result<Self> {
        let charsmap = std::fs::read(dir.join("charsmap.bin")).context("reading charsmap.bin")?;
        let normaliser = spm_precompiled::Precompiled::from(&charsmap)
            .map_err(|e| anyhow::anyhow!("charsmap: {e:?}"))?;
        let text = std::fs::read_to_string(dir.join("pieces.tsv")).context("reading pieces.tsv")?;
        let mut pieces = HashMap::new();
        let (mut max_piece, mut min_score) = (0usize, f32::MAX);
        let mut special = HashMap::new();
        for (i, line) in text.lines().enumerate() {
            let (score, piece) = line
                .split_once('\t')
                .with_context(|| format!("pieces.tsv line {}", i + 1))?;
            let score: f32 = score.parse()?;
            let id = i as u32;
            match piece {
                "<s>" | "</s>" | "<unk>" | "<pad>" | "<mask>" => {
                    special.insert(piece.to_string(), id);
                }
                _ => {
                    max_piece = max_piece.max(piece.len());
                    min_score = min_score.min(score);
                    pieces.insert(piece.as_bytes().to_vec(), (id, score));
                }
            }
        }
        let get = |k: &str| {
            special
                .get(k)
                .copied()
                .ok_or_else(|| anyhow::anyhow!("pieces.tsv has no {k}"))
        };
        Ok(Self {
            pieces,
            max_piece,
            min_score,
            unk_id: get("<unk>")?,
            bos_id: get("<s>")?,
            eos_id: get("</s>")?,
            normaliser,
        })
    }

    /// Token ids with `<s>` and `</s>`, truncated to `max_len` in total.
    pub fn encode(&self, text: &str, max_len: usize) -> Vec<u32> {
        let mut ids = Vec::with_capacity(32);
        ids.push(self.bos_id);
        let budget = max_len.saturating_sub(2);
        'words: for word in self.words(text) {
            for id in self.segment(&word) {
                if ids.len() > budget {
                    break 'words;
                }
                ids.push(id);
            }
        }
        ids.push(self.eos_id);
        ids
    }

    /// Normalise, then split the way Metaspace does: spaces become ▁, the
    /// text gets a leading ▁, and each word keeps the ▁ it starts with.
    fn words(&self, text: &str) -> Vec<String> {
        let normalised = self.normaliser.normalize_string(text);
        let mut collapsed = String::with_capacity(normalised.len() + 1);
        let mut last_space = false;
        for c in normalised.chars() {
            if c == ' ' {
                if !last_space {
                    collapsed.push(SPACE);
                }
                last_space = true;
            } else {
                collapsed.push(c);
                last_space = false;
            }
        }
        let mut words = Vec::new();
        let mut cur = String::new();
        for c in collapsed.chars() {
            if c == SPACE && !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            cur.push(c);
        }
        if !cur.is_empty() {
            words.push(cur);
        }
        // Metaspace with add_prefix_space: the first word gets a ▁ too.
        if let Some(first) = words.first_mut()
            && !first.starts_with(SPACE)
        {
            first.insert(0, SPACE);
        }
        words
    }

    /// The best segmentation of one word: Viterbi over the lattice of every
    /// vocabulary piece that is a prefix of the remaining bytes, with an
    /// unknown-character node wherever no single-character piece exists.
    fn segment(&self, word: &str) -> Vec<u32> {
        let bytes = word.as_bytes();
        let n = bytes.len();
        // Character boundaries, so a piece never ends inside a code point.
        let boundary: Vec<bool> = (0..=n)
            .map(|i| i == n || word.is_char_boundary(i))
            .collect();
        let unk_score = self.min_score - UNK_PENALTY;

        // best[i]: (score, piece length, id) of the best path ending at byte i.
        let mut best: Vec<Option<(f32, usize, u32)>> = vec![None; n + 1];
        best[0] = Some((0.0, 0, 0));
        for start in 0..n {
            if !boundary[start] {
                continue;
            }
            let Some((base, _, _)) = best[start] else {
                continue;
            };
            let char_len = word[start..].chars().next().map_or(1, char::len_utf8);
            let mut single = false;
            let limit = n.min(start + self.max_piece);
            for end in start + 1..=limit {
                if !boundary[end] {
                    continue;
                }
                if let Some(&(id, score)) = self.pieces.get(&bytes[start..end]) {
                    let total = base + score;
                    if end - start == char_len {
                        single = true;
                    }
                    if best[end].is_none_or(|(s, _, _)| total > s) {
                        best[end] = Some((total, end - start, id));
                    }
                }
            }
            if !single {
                let end = start + char_len;
                let total = base + unk_score;
                if best[end].is_none_or(|(s, _, _)| total > s) {
                    best[end] = Some((total, char_len, self.unk_id));
                }
            }
        }

        let mut out = Vec::new();
        let mut pos = n;
        while pos > 0 {
            let (_, len, id) = best[pos].expect("every boundary is reachable");
            out.push(id);
            pos -= len;
        }
        out.reverse();
        out
    }
}

/// Write the compact form of a `tokenizer.json` beside it: one line per
/// piece, `score<TAB>piece`, in id order, and the raw precompiled charsmap.
///
/// Done once after the download so loading never parses 17 MB of JSON — the parse alone
/// leaves 150 MB behind in the allocator.
pub fn convert(dir: &Path) -> Result<()> {
    let json: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("tokenizer.json")).context("reading tokenizer.json")?,
    )?;
    let vocab = json["model"]["vocab"]
        .as_array()
        .context("tokenizer.json has no Unigram vocab")?;
    let mut tsv = String::with_capacity(vocab.len() * 16);
    for entry in vocab {
        let piece = entry[0].as_str().context("piece is not a string")?;
        let score = entry[1].as_f64().context("score is not a number")?;
        anyhow::ensure!(
            !piece.contains(['\t', '\n']),
            "a piece contains a tab or newline"
        );
        tsv.push_str(&format!("{score}\t{piece}\n"));
    }
    let charsmap = json["normalizer"]["normalizers"]
        .as_array()
        .and_then(|ns| ns.iter().find(|n| n["type"] == "Precompiled"))
        .and_then(|n| n["precompiled_charsmap"].as_str())
        .context("tokenizer.json has no precompiled charsmap")?;
    use base64::Engine;
    let charsmap = base64::engine::general_purpose::STANDARD
        .decode(charsmap)
        .context("charsmap is not base64")?;
    std::fs::write(dir.join("pieces.tsv"), tsv)?;
    std::fs::write(dir.join("charsmap.bin"), charsmap)?;
    // 17 MB nothing reads again. The parity test below wants it, and fetches
    // its own copy rather than making every install keep one.
    std::fs::remove_file(dir.join("tokenizer.json"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference implementation and this one, over a corpus that has
    /// every awkward case this project sees: several scripts, emoji, runs of
    /// spaces, leading and trailing spaces, numbers, dates, long words. Needs
    /// the model on disk: `DELIAS_HOME=... cargo test --release --lib spm -- --ignored`.
    #[test]
    #[ignore]
    fn matches_the_reference_tokenizer_exactly() {
        let dir = crate::local_embed::model_dir(&crate::config::Config::load().home);
        let ours = Spm::load(&dir).unwrap();
        // An install keeps only the compact form, so the reference is fetched.
        let reference = std::env::temp_dir().join("e5-parity-tokenizer.json");
        if !reference.exists() {
            let url =
                "https://huggingface.co/intfloat/multilingual-e5-small/resolve/main/tokenizer.json";
            let mut resp = ureq::get(url)
                .call()
                .expect("fetching the reference tokenizer");
            let mut file = std::fs::File::create(&reference).unwrap();
            std::io::copy(&mut resp.body_mut().as_reader(), &mut file).unwrap();
        }
        let mut theirs = tokenizers::Tokenizer::from_file(&reference).unwrap();
        theirs
            .with_truncation(Some(tokenizers::TruncationParams {
                max_length: 512,
                ..Default::default()
            }))
            .unwrap();

        let mut corpus: Vec<String> = [
            "passage: Caroline is originally from Sweden",
            "query: where did Caroline move from four years ago?",
            "  leading and   multiple    spaces ",
            "Мелани ходила в поход с детьми за несколько недель до 13 сентября 2023 года.",
            "日本語のテキストと中文混合，还有emoji 🎨🏕️ and café naïve résumé",
            "deploys go through GitHub Actions, never CircleCI — budget $70K by 2024-05-01",
            "a",
            "",
            "supercalifragilisticexpialidocious antidisestablishmentarianism",
            "tabs\tand\nnewlines are whitespace too",
            "Ünïcödé wïth cömbining marks: e\u{301} vs \u{e9}",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        if let Ok(path) = std::env::var("DELIAS_PARITY_CORPUS") {
            corpus.extend(
                std::fs::read_to_string(path)
                    .unwrap()
                    .lines()
                    .map(str::to_string),
            );
        }

        let mut mismatches = 0;
        for text in &corpus {
            let a = ours.encode(text, 512);
            let b: Vec<u32> = theirs
                .encode(text.as_str(), true)
                .unwrap()
                .get_ids()
                .to_vec();
            if a != b {
                mismatches += 1;
                eprintln!("MISMATCH {text:?}\n  ours   {a:?}\n  theirs {b:?}");
            }
        }
        assert_eq!(
            mismatches,
            0,
            "{mismatches} of {} texts differ",
            corpus.len()
        );

        // The one intended difference: the reference lifts literal "<s>" and
        // "</s>" out of the text as control tokens. Here they are text. A note
        // that happens to contain them must not be able to insert a sequence
        // boundary into its own vector.
        let a = ours.encode("<s> literal </s> in text", 512);
        assert_eq!(
            a.iter()
                .filter(|&&id| id == ours.bos_id || id == ours.eos_id)
                .count(),
            2
        );
    }
}
