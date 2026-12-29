//! What the user has to say twice stays in front of the agent, in their words.
//!
//! A sentence the user types that means the same as one they typed in another
//! session, or hours earlier, is the user re-telling the agent something it
//! should have kept. That sentence becomes a pin: a memory holding the user's
//! own wording, shown in a block of its own at every session start, after a
//! compaction too. Nothing here asks a model to write anything — the
//! detector is the local embedding model and a few rules about length, code
//! and question marks, and the pin is what the user typed.
//!
//! Most re-tellings are not rules: questions, complaints about the state of
//! the work, one-off tasks. With a key for the decision model each one is
//! asked about, with the end of the agent's message the user was answering
//! and, if it reads as a rule, the typed message around it, and only a
//! standing rule of the user's own is pinned; what it turns down is not
//! listed at all, and what it did not answer about, where no pin covers it
//! already — like everything, without a key — waits as a candidate the user
//! approves with `delias rules --pin`.
//! Without a key a shown pin is never changed by what is typed: a re-telling
//! of it, the reverse of it too, waits beside it, and approving that takes
//! the pin's place.
//!
//! No word lists: whether a sentence reads like a rule is asked of the same
//! cross-lingual model, against a few English examples (`Gate`), so nothing
//! is tied to one language's words. Known limit: both re-telling thresholds
//! and `RULE_FLOOR` were set on one owner's two languages, and other
//! languages were checked on hand-written sentences only.

use crate::llm::{AnyEmbedder, Voucher};
use crate::project::Moves;
use crate::store::{NewMemory, RETOLD, RETOLD_CANDIDATE, Store, View};
use crate::transcript::{Entry, Role};
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex, OnceLock, mpsc};

/// A sentence shorter than this is not compared: "делай как раньше" says
/// nothing that stands on its own.
const MIN_WORDS: usize = 4;
/// Cosine at or above which a new sentence repeats an earlier one.
const RETOLD_AT: f32 = 0.88;
/// Cosine at or above which two pins are one rule, and the newer wording wins.
pub const SAME_PIN: f32 = 0.92;
/// Within one session, a sentence this long ago counts as said before.
const APART: i64 = 2 * 3600;
/// How much of the agent's previous message the decision model is shown.
const CONTEXT_CHARS: usize = 400;
/// How far back in a transcript that message is looked for.
const LOOKBACK: u64 = 2 << 20;
/// The longest stretch of a sentence that is embedded.
const EMBED_CHARS: usize = 1900;
/// About how much of a session start the pins may take.
pub const BLOCK_CHARS: usize = 6000;

/// One sentence the user typed, and where.
#[derive(Debug, Clone)]
pub struct Said {
    pub project: String,
    pub session: String,
    pub said_at: i64,
    pub text: String,
    /// The typed message it stood in, cleaned the same way.
    pub message: String,
    /// `transcript:<path>#<offset of the line>`, the form evidence reads.
    pub source_ref: String,
}

/// What became of one sentence.
#[derive(Debug, Clone, PartialEq)]
pub enum Seen {
    /// Kept; it repeats nothing.
    New,
    /// Already kept (the same line read twice), or said where nothing is kept:
    /// a discarded session, or one that was off.
    Again,
    /// A re-telling. `asked`: whether the decision model was asked about it;
    /// `active`: pinned (shown), else a candidate; `merged`: earlier pins and
    /// candidates it replaced; `covered`: not stored — with a decision
    /// model, it turned the line down or the line is a question; or a pin
    /// stands that the line does not change: a question about it, or a line
    /// the model did not answer about.
    Retold {
        asked: bool,
        active: bool,
        merged: usize,
        covered: bool,
    },
    /// A re-telling of a rule the user forgot: not stored again.
    Forgotten,
    /// Not kept: it reads like a go-ahead, a question or a remark, not a rule.
    NotARule,
}

// ---------------------------------------------------------------- the words

/// The sentences of a typed turn that could be a rule: split, cleaned, and
/// put through the word rules. One wholly inside quotation marks is somebody
/// else's and is left out.
pub fn sentences(text: &str) -> Vec<String> {
    let text = clean(text);
    let quotes = quoted(&text);
    let mut from = 0;
    let mut out = split(&text);
    out.retain(|s| {
        // Every part is a stretch of the text, and they come in order.
        let at = text[from..].find(s).map_or(from, |i| from + i);
        from = at + s.len();
        let own = s
            .char_indices()
            .any(|(i, c)| c.is_alphanumeric() && !quotes.iter().any(|q| q.contains(&(at + i))));
        own && keep(s)
    });
    out
}

/// Quotation marks: what opens, and what may close it. Not the apostrophes:
/// `'em` and `users'` would quote what stands between them.
const QUOTES: &[(char, &str)] = &[
    ('"', "\""),
    ('“', "”"),
    ('”', "”"),
    ('„', "“”"),
    ('‚', "‘’"),
    ('«', "»"),
    ('»', "«"),
    ('‹', "›"),
    ('「', "」"),
    ('『', "』"),
    ('＂', "＂"),
];

/// The stretches of the text inside quotation marks. A mark opens one only
/// where no word runs into it, and closes one only where none follows, so an
/// apostrophe or an inch sign is neither; one never closed opens nothing.
fn quoted(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut rest = 0;
    while let Some((at, open, close)) = text[rest..].char_indices().find_map(|(i, c)| {
        let close = QUOTES.iter().find(|(open, _)| *open == c)?.1;
        let word_before = text[..rest + i].chars().next_back().is_some_and(wordy);
        (!word_before).then_some((rest + i, c, close))
    }) {
        let inside = at + open.len_utf8();
        let end = text[inside..].char_indices().find(|(i, c)| {
            let after = text[inside + i + c.len_utf8()..].chars().next();
            close.contains(*c) && !after.is_some_and(wordy)
        });
        rest = match end {
            Some((i, c)) => {
                out.push(inside..inside + i);
                inside + i + c.len_utf8()
            }
            None => inside,
        };
    }
    out
}

/// A letter or digit of a script that puts spaces between words: one beside a
/// quotation mark there makes it part of the word. Not Korean, where a
/// particle follows the closing mark.
fn wordy(c: char) -> bool {
    c.is_alphanumeric() && !unspaced(c) && !('가'..='힣').contains(&c)
}

fn keep(s: &str) -> bool {
    words(s) >= MIN_WORDS && !junk(s)
}

/// The user's own words: no shell command typed in bash mode, no paste, no
/// image marker, no URL.
fn clean(text: &str) -> String {
    if text.trim_start().starts_with("<bash-input") {
        return String::new();
    }
    let mut t = strip_pastes(text);
    t = strip_images(&t);
    strip_urls(&t).trim().to_string()
}

const PASTE: &str = "<pasted_content";
const PASTE_END: &str = "</pasted_content";

/// The text without what its agent marked as pasted. A long turn arrives with
/// its middle cut out, and a mark of a paste may have gone with it, so each
/// half is cleaned alone: in the first a paste never closed runs to the cut,
/// in the second one never opened runs from it.
fn strip_pastes(text: &str) -> String {
    let Some((head, tail)) = crate::transcript::halves(text) else {
        return strip_whole_pastes(text);
    };
    let head = strip_whole_pastes(head);
    let head = head
        .split_once(PASTE)
        .map_or(head.as_str(), |(typed, _)| typed);
    let tail = match tail.split_once(PASTE_END) {
        Some((pasted, after)) if !pasted.contains(PASTE) => {
            after.split_once('>').map_or("", |(_, typed)| typed)
        }
        _ => tail,
    };
    format!(
        "{head}{}{}",
        crate::transcript::CUT,
        strip_whole_pastes(tail)
    )
}

fn strip_whole_pastes(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(s) = rest.find(PASTE) {
        let after = &rest[s..];
        let closed = after.find('>').and_then(|o| {
            let body = &after[o + 1..];
            // Its own end mark: the text pasted can hold one of another id.
            let own = format!("{PASTE_END}{}>", &after[PASTE.len()..o]);
            let c = body.find(&own).or_else(|| body.find(PASTE_END))?;
            let end = body[c..].find('>')?;
            Some(o + 1 + c + end + 1)
        });
        let Some(len) = closed else { break };
        out.push_str(&rest[..s]);
        out.push(' ');
        rest = &rest[s + len..];
    }
    out.push_str(rest);
    out
}

fn strip_images(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(s) = rest.find("[Image #") {
        let digits = rest[s + 8..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .count();
        if digits > 0 && rest[s + 8 + digits..].starts_with(']') {
            out.push_str(&rest[..s]);
            out.push(' ');
            rest = &rest[s + 9 + digits..];
        } else {
            out.push_str(&rest[..s + 1]);
            rest = &rest[s + 1..];
        }
    }
    out.push_str(rest);
    out
}

fn strip_urls(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    loop {
        let at = [rest.find("http://"), rest.find("https://")]
            .into_iter()
            .flatten()
            .min();
        let Some(s) = at else { break };
        out.push_str(&rest[..s]);
        out.push(' ');
        let len = rest[s..]
            .find(char::is_whitespace)
            .unwrap_or(rest.len() - s);
        rest = &rest[s + len..];
    }
    out.push_str(rest);
    out
}

/// One sentence per line, list item, `;`-clause, or sentence-ending
/// punctuation: followed by a space, or a full-width stop.
fn split(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |part: &str| {
        let p = part
            .trim_start_matches(|c: char| c.is_whitespace() || "-*•>+".contains(c))
            .trim();
        if !p.is_empty() {
            out.push(p.to_string());
        }
    };
    for line in text.split('\n') {
        let chars: Vec<char> = items_to_lines(line).chars().collect();
        let mut part = String::new();
        for (i, &c) in chars.iter().enumerate() {
            let after_stop = i > 0 && ".!?…؟".contains(chars[i - 1]);
            if "\n;；؛".contains(c) || (c.is_whitespace() && after_stop) {
                push(&part);
                part.clear();
            } else {
                part.push(c);
                // Chinese and Japanese end a sentence with no space after it.
                if "。！？".contains(c) {
                    push(&part);
                    part.clear();
                }
            }
        }
        push(&part);
    }
    out
}

/// "1) a 2) b" → a line per item: a one- or two-digit number with `)` or
/// `.`, at the start or after a space, and a space after it.
fn items_to_lines(line: &str) -> String {
    let c: Vec<char> = line.chars().collect();
    let item = |at: &[char]| {
        [2, 1].into_iter().find_map(|d| {
            (at.len() > d + 1
                && at[..d].iter().all(char::is_ascii_digit)
                && matches!(at[d], ')' | '.')
                && at[d + 1].is_whitespace())
            .then_some(d + 2)
        })
    };
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < c.len() {
        if (i == 0 || c[i - 1].is_whitespace())
            && let Some(n) = item(&c[i..])
        {
            out.push('\n');
            i += n;
            continue;
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// How many words: runs of letters, where a run in a script written without
/// spaces counts a word for every two of its characters.
fn words(t: &str) -> usize {
    t.split(|c: char| !c.is_alphabetic())
        .filter(|w| !w.is_empty())
        .map(|w| {
            let unspaced = w.chars().filter(|c| unspaced(*c)).count();
            usize::from(unspaced < w.chars().count()) + unspaced.div_ceil(2)
        })
        .sum()
}

/// Han, kana, and the scripts of South-East Asia written without spaces.
/// Known limit: two characters a word was checked on Chinese and Japanese only.
pub(crate) fn unspaced(c: char) -> bool {
    matches!(c as u32,
        0x0E00..=0x0EFF | 0x1000..=0x109F | 0x1780..=0x17FF | 0x3040..=0x30FF
        | 0x31F0..=0x31FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF
        | 0x20000..=0x2FA1F)
}

/// Code or a log, or a question.
fn junk(t: &str) -> bool {
    let chars: Vec<char> = t.chars().filter(|c| !c.is_whitespace()).collect();
    let letters = chars.iter().filter(|c| c.is_alphabetic()).count();
    chars.is_empty()
        || (letters as f64) / (chars.len() as f64) < 0.65
        || [
            "```",
            "=>",
            "();",
            "</",
            "/>",
            "Traceback",
            "Error:",
            "error[",
        ]
        .iter()
        .any(|k| t.contains(k))
        || is_question(t)
}

/// A question by its mark (`?`, `？`, `؟`, a leading `¿`): never kept, never
/// asked about, never pinned unasked.
pub fn is_question(t: &str) -> bool {
    let t = t.trim();
    t.ends_with(['?', '？', '؟']) || t.starts_with('¿')
}

// ---------------------------------------------------------------- the turns

/// The sentences of one transcript entry worth comparing: a turn the user
/// typed, in a project, at a known time. `line_at` is the byte offset of the
/// entry's line in `path`.
pub fn said_in(entry: &Entry, path: &str, line_at: u64, moves: &Moves) -> Vec<Said> {
    if entry.role != Role::User
        || entry.is_summary
        || entry.is_report
        || !entry.typed_by_a_person()
        || entry.session_id.is_empty()
        || !crate::transcript::typed_by_user(&entry.text)
        || entry.text.starts_with("[Request interrupted")
    {
        return Vec::new();
    }
    let (Some(cwd), Some(said_at)) = (
        entry.cwd.as_deref(),
        entry.timestamp.as_deref().and_then(crate::watcher::said_at),
    ) else {
        return Vec::new();
    };
    let project = moves.resolve(cwd);
    let message = clean(&entry.text);
    sentences(&entry.text)
        .into_iter()
        .map(|text| Said {
            project: project.clone(),
            session: entry.session_id.clone(),
            said_at,
            text,
            message: message.clone(),
            source_ref: format!("transcript:{path}#{line_at}"),
        })
        .collect()
}

/// The windows a read must stay out of: see `crate::watcher::unread_windows`.
type Pauses = [(String, Option<String>)];

/// The end of the agent's last message before the line `source_ref` names,
/// passing over whatever was said while capture was paused.
fn agent_before(source_ref: &str, pauses: &Pauses) -> Option<String> {
    let (path, at) = source_ref.strip_prefix("transcript:")?.rsplit_once('#')?;
    let at: u64 = at.parse().ok()?;
    let from = at.saturating_sub(LOOKBACK);
    let mut file = std::fs::File::open(path).ok()?;
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::new();
    file.take(at - from).read_to_end(&mut buf).ok()?;
    let body = match from {
        0 => &buf[..],
        _ => &buf[buf.iter().position(|b| *b == b'\n')? + 1..],
    };
    let (_, entries) = crate::transcript::parse_chunk(body);
    let last = entries.into_iter().rev().map(|(_, e)| e).find(|e| {
        e.role == Role::Assistant
            && !e.is_report
            && !pauses.iter().any(|(from, until)| {
                crate::watcher::muted(e.timestamp.as_deref(), from, until.as_deref())
            })
    })?;
    let n = last.text.chars().count();
    let tail: String = last
        .text
        .chars()
        .skip(n.saturating_sub(CONTEXT_CHARS))
        .collect();
    Some(tail.trim().to_string())
}

// ---------------------------------------------------------------- the pins

/// Vectors for sentences, in order: the local model, or a stand-in in tests.
pub type Embed<'a> = dyn Fn(&[String]) -> anyhow::Result<Vec<Vec<f32>>> + 'a;

/// What standing rules sound like. English only, for a cross-lingual model:
/// how that holds in six other languages is in bench/README.md.
const RULE_LIKE: &[&str] = &[
    "Always reply to me in Russian.",
    "Use pnpm instead of npm for every install.",
    "Never deploy to production on Fridays.",
    "Do not touch the files under the vendor directory.",
    "The API keys live in the .env file at the project root.",
    "Ask me before you delete anything.",
    "Keep every function under fifty lines.",
    "We store all timestamps in UTC.",
    "Do not add new dependencies without my approval.",
    "Every change goes through staging before it reaches users.",
    "Prefer plain SQL over an ORM in this project.",
    "Stop writing long summaries at the end of your answers.",
];

/// What a user types again that is not a rule: a go-ahead, a question with
/// no mark, a word on how the work stands, a one-off task.
const NOT_RULES: &[&str] = &[
    "Ok, do it.",
    "Sure, sounds good, let's go.",
    "Great, move on to the next one.",
    "Yes please, push and deploy.",
    "how does the cache work here",
    "where did you put the new handler",
    "Can you explain why it is slow",
    "The build is red after your last commit.",
    "Hmm, the button still looks wrong on mobile.",
    "I tried it and nothing happens.",
    "Looks great now.",
    "Rename the variable in that function.",
    "Add a loading spinner to the dashboard page.",
    "Look at the error in the console and fix it.",
];

/// How far along `Gate::toward_rules` a sentence must lie to be kept. Set on
/// the first half of the owner's transcripts: bench/README.md, "Re-told rules
/// in any language".
const RULE_FLOOR: f32 = -0.008;

/// Which way is "a rule" for the local model: the mean of the rule-like
/// sentences above minus the mean of the rest. Empty, it keeps everything: a
/// test's stand-in vectors mean nothing beside it.
#[derive(Default)]
pub struct Gate {
    toward_rules: Vec<f32>,
    /// What it turned away: a stretch read again while its batch waits is
    /// offered again, and these are not worth a vector twice.
    turned_away: Mutex<HashSet<(String, i64, String)>>,
}

fn said_key(s: &Said) -> (String, i64, String) {
    (s.session.clone(), s.said_at, s.text.clone())
}

impl Gate {
    pub fn new(embed: &Embed<'_>) -> anyhow::Result<Self> {
        let all: Vec<String> = RULE_LIKE
            .iter()
            .chain(NOT_RULES)
            .map(|s| s.to_string())
            .collect();
        let vectors = embed(&all)?;
        let (rules, others) = vectors.split_at(RULE_LIKE.len());
        let mean =
            |set: &[Vec<f32>], i: usize| set.iter().map(|v| v[i]).sum::<f32>() / set.len() as f32;
        let dims = vectors.first().map_or(0, Vec::len);
        Ok(Self {
            toward_rules: (0..dims)
                .map(|i| mean(rules, i) - mean(others, i))
                .collect(),
            ..Self::default()
        })
    }

    /// Does a sentence with this vector read like a rule?
    pub fn admits(&self, vector: &[f32]) -> bool {
        self.toward_rules.is_empty()
            || self
                .toward_rules
                .iter()
                .zip(vector)
                .map(|(a, b)| a * b)
                .sum::<f32>()
                >= RULE_FLOOR
    }
}

/// How old a line must be before a decision model is asked about it: the
/// wait a job has (`watcher::SETTLE_SECS`), two seconds under test.
const DECIDE_AFTER_SECS: i64 = if cfg!(test) {
    2
} else {
    crate::watcher::SETTLE_SECS
};

/// Keep each sentence and pin the ones that repeat an earlier one.
///
/// The store is locked only around its own work: embedding and asking the
/// decision model happen with it free.
pub fn observe(
    store: &Mutex<Store>,
    embed: &Embed<'_>,
    gate: &Gate,
    decider: Option<&dyn Voucher>,
    said: &[Said],
) -> anyhow::Result<Vec<Seen>> {
    let mut seen = Vec::with_capacity(said.len());
    // Not from a discarded session, nor what was said while it kept nothing,
    // though it records again now: a waiting stretch is read after the
    // switch, either way. Times here are whole seconds, so a line said in
    // the second of a switch counts as said on the side that keeps nothing.
    let unkept = |st: &Store, s: &Said| -> rusqlite::Result<bool> {
        let second = s.said_at * 1000;
        Ok(st.session_discarded(&s.session)
            || !st
                .modes_between(&s.session, second, second + 999)?
                .iter()
                .all(|m| m.record))
    };
    // Before embedding: a stretch whose batch is still waiting is offered
    // on every pass, and only its new lines are worth a vector.
    let said: Vec<&Said> = {
        let st = store.lock().unwrap();
        let mut fresh = Vec::new();
        for s in said {
            if unkept(&st, s)? || st.has_sentence(&s.session, s.said_at, &s.text)? {
                seen.push(Seen::Again);
            } else if gate.turned_away.lock().unwrap().contains(&said_key(s)) {
                seen.push(Seen::NotARule);
            } else {
                fresh.push(s);
            }
        }
        fresh
    };
    if said.is_empty() {
        return Ok(seen);
    }
    let texts: Vec<String> = said
        .iter()
        .map(|s| s.text.chars().take(EMBED_CHARS).collect())
        .collect();
    let vectors = embed(&texts)?;
    for (s, vector) in said.into_iter().zip(vectors) {
        if !gate.admits(&vector) {
            let mut away = gate.turned_away.lock().unwrap();
            // Known limit: past this many lines it forgets them all, and
            // embeds a waiting stretch's lines once more.
            if away.len() >= 10_000 {
                away.clear();
            }
            away.insert(said_key(s));
            seen.push(Seen::NotARule);
            continue;
        }
        // With a decision model, a line is kept and compared only once it is
        // as old as a job must be before it is read: an agent's switch to
        // off, asked for in that very line, lands first, and nothing of it
        // is sent. Each line waits for its own time, so a burst waits once.
        if decider.is_some() {
            let wait = s.said_at + DECIDE_AFTER_SECS - crate::store::now();
            if wait > 0 {
                std::thread::sleep(std::time::Duration::from_secs(
                    wait.min(DECIDE_AFTER_SECS) as u64
                ));
            }
        }
        let (earlier, near, forgotten, pauses) = {
            let st = store.lock().unwrap();
            // Where its folder is now: the line may have waited since before
            // the folder moved.
            let project = st.moves()?.follow(&s.project);
            // Asked again under the lock that keeps it: a switch to off
            // landing while it was embedded drops only what is already kept.
            if unkept(&st, s)?
                || !st.add_sentence(
                    &project,
                    &s.session,
                    s.said_at,
                    &s.text,
                    &vector,
                    Some(&s.source_ref),
                )?
            {
                seen.push(Seen::Again);
                continue;
            }
            let Some(earlier) =
                st.said_before(&project, &s.session, s.said_at, &vector, RETOLD_AT, APART)?
            else {
                seen.push(Seen::New);
                continue;
            };
            // The pins this re-telling is about: close to the new sentence,
            // or to the earlier one it repeats — which is often the very
            // sentence a pin holds, where the new one, a reversal say, may
            // sit just under the pin's own threshold.
            // The scope its pin will be written in, and only that one's pins.
            let shelf = View::exactly(Some(project)).within(st.default_scope()?);
            let mut near = st.pins_near(&shelf, &vector, SAME_PIN, "active")?;
            for pin in st.pins_near(&shelf, &earlier.vector, SAME_PIN, "active")? {
                if !near.contains(&pin) {
                    near.push(pin);
                }
            }
            let forgotten = !st
                .pins_near(&shelf, &vector, SAME_PIN, "forgotten")?
                .is_empty()
                || !st
                    .pins_near(&shelf, &earlier.vector, SAME_PIN, "forgotten")?
                    .is_empty();
            (
                earlier,
                near,
                forgotten,
                crate::watcher::unread_windows(&st),
            )
        };
        // Forgotten by the user: the same rule does not come back, and
        // nothing is asked about it.
        if forgotten {
            seen.push(Seen::Forgotten);
            continue;
        }
        let pinned = near.iter().any(|(_, agent)| agent == RETOLD);
        // A question about a rule is not a new word on it.
        if pinned && is_question(&s.text) {
            seen.push(Seen::Retold {
                asked: false,
                active: false,
                merged: 0,
                covered: true,
            });
            continue;
        }
        // The user's latest word wins: a pin holds the sentence just said —
        // its words, its time, where it was said — whatever an earlier
        // wording was, longer or shorter, the same rule or its reverse.
        let (asked, ruled) = decide(decider, s, &earlier.text, &pauses);
        let active = match ruled {
            Some(true) => true,
            // Without a key nothing reaches a session unapproved, and the
            // newest wording waits; a pin it re-words stays shown until the
            // user approves it, and then it takes the pin's place
            // (`Store::release`). With a key this is the model not answering,
            // and no answer is not a no: the line waits too.
            None if decider.is_none() || !pinned => false,
            // Turned down: not a standing rule — a one-off ("push it to main
            // this once"), a complaint. Not left waiting for the user, who
            // would be handed everything the model already sifted out; its
            // sentence is kept, so said again it is asked about again. A pin
            // or a candidate it resembles is the last rule stated and stays
            // as it was, as a pin does when the model did not answer.
            Some(false) | None => {
                seen.push(Seen::Retold {
                    asked,
                    active: false,
                    merged: 0,
                    covered: true,
                });
                continue;
            }
        };
        let mut new = NewMemory::new(s.text.clone());
        new.kind = "procedural".into();
        new.project = Some(s.project.clone());
        new.agent = if active { RETOLD } else { RETOLD_CANDIDATE }.into();
        new.session_id = Some(s.session.clone());
        new.source = "extraction".into();
        new.source_ref = Some(s.source_ref.clone());
        new.said_at = Some(s.said_at);
        // A candidate replaces only candidates: what is shown changes only
        // by the decision model's word or the user's.
        let (replaces, rewords): (Vec<_>, Vec<_>) = near
            .into_iter()
            .partition(|(_, agent)| active || agent != RETOLD);
        let ids = |v: Vec<(String, String)>| v.into_iter().map(|(id, _)| id).collect::<Vec<_>>();
        let (replaces, rewords) = (ids(replaces), ids(rewords));
        // The pins it re-words are kept with it, so approving it replaces
        // them however far its own wording sits from theirs. Not once a
        // switch to off, landing while the model was asked, dropped the
        // sentence.
        let mut st = store.lock().unwrap();
        if !st.has_sentence(&s.session, s.said_at, &s.text)? {
            seen.push(Seen::Again);
            continue;
        }
        st.pin(new, &vector, &replaces, &rewords)?;
        drop(st);
        seen.push(Seen::Retold {
            asked,
            active,
            merged: replaces.len(),
            covered: false,
        });
    }
    Ok(seen)
}

/// Whether the decision model was asked, and what it said: is the line a
/// standing rule, `None` for no answer. A question is never asked about;
/// without a decision model nothing is.
fn decide(
    decider: Option<&dyn Voucher>,
    said: &Said,
    other: &str,
    pauses: &Pauses,
) -> (bool, Option<bool>) {
    let Some(decider) = decider else {
        return (false, None);
    };
    if is_question(&said.text) {
        return (false, Some(false));
    }
    let context = agent_before(&said.source_ref, pauses).unwrap_or_default();
    match decider.standing_rule(&said.text, other, &said.message, &context) {
        Ok(answer) => (true, answer),
        Err(e) => {
            tracing::warn!("{} could not read a re-told line: {e}", decider.describe());
            (true, None)
        }
    }
}

// ---------------------------------------------------------------- the thread

static OFFERS: OnceLock<mpsc::Sender<Vec<Said>>> = OnceLock::new();

/// Everything offered, for a test to look through by its own path.
#[cfg(test)]
pub(crate) static OFFERED: Mutex<Vec<Said>> = Mutex::new(Vec::new());

/// Hand typed sentences to the thread that compares them. A no-op where no
/// thread runs: a test, or the CLI.
pub fn offer(said: Vec<Said>) {
    #[cfg(test)]
    OFFERED.lock().unwrap().extend(said.iter().cloned());
    if !said.is_empty()
        && let Some(tx) = OFFERS.get()
    {
        let _ = tx.send(said);
    }
}

/// Compare what the user types, off the watcher's thread: embedding and the
/// decision model take time the watcher should not wait on.
///
/// Only with the local model. Both thresholds are cosines of that model, and
/// another one scores paraphrases on a scale of its own — so with no local
/// model nothing is kept or compared at all.
pub fn spawn(
    store: Arc<Mutex<Store>>,
    embedder: Arc<OnceLock<AnyEmbedder>>,
    decider: Option<Box<dyn Voucher>>,
) {
    let (tx, rx) = mpsc::channel::<Vec<Said>>();
    if OFFERS.set(tx).is_err() {
        return;
    }
    std::thread::spawn(move || {
        let mut gate = None;
        for said in rx {
            let Some(e @ AnyEmbedder::Local(_)) = embedder.get() else {
                continue;
            };
            let embed = |t: &[String]| e.embed(t);
            if gate.is_none() {
                gate = Gate::new(&embed)
                    .inspect_err(|err| {
                        tracing::warn!("could not embed what rules sound like: {err}")
                    })
                    .ok();
            }
            let Some(gate) = &gate else { continue };
            if let Err(err) = observe(&store, &embed, gate, decider.as_deref(), &said) {
                tracing::warn!("could not compare what was typed: {err}");
            }
        }
    });
}

/// Is the local model the one making vectors, so re-tellings are noticed?
pub fn noticing(embedder: &OnceLock<AnyEmbedder>) -> bool {
    matches!(embedder.get(), Some(AnyEmbedder::Local(_)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Memory;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_turn_is_cut_into_sentences_items_and_clauses() {
        assert_eq!(
            split("1) всегда пиши тесты 2) никогда не пушь в main; используй pnpm. Done! ok"),
            vec![
                "всегда пиши тесты",
                "никогда не пушь в main",
                "используй pnpm.",
                "Done!",
                "ok"
            ]
        );
        assert_eq!(
            split("- first point\n  * second... third\n> quoted"),
            vec!["first point", "second...", "third", "quoted"]
        );
        // Not an item: three digits, or no space after the number.
        assert_eq!(split("version 123. is out"), vec!["version 123.", "is out"]);
        assert_eq!(split("use v1.2 here"), vec!["use v1.2 here"]);
    }

    #[test]
    fn what_the_user_did_not_word_themselves_is_cut_out() {
        assert_eq!(clean("<bash-input>git push</bash-input>"), "");
        assert_eq!(
            clean(
                "see https://x.io/a?b=1 and [Image #2] then <pasted_content id=1>long log</pasted_content> done"
            ),
            "see   and   then   done"
        );
        // An unclosed paste is left as it is.
        assert_eq!(clean("a <pasted_content x"), "a <pasted_content x");
    }

    /// A paste is left out of a turn so long that its middle was cut, wherever
    /// the cut falls in it or in its marks, with another paste beside it and
    /// with a line of its own that looks like the cut.
    #[test]
    fn a_paste_that_lost_a_mark_to_the_cut_is_still_left_out() {
        let paste = |n: usize| {
            let body = "QQQQ QQQ\n…\n".repeat(n);
            format!("<pasted_content id=1>{body}</pasted_content id=1>")
        };
        let typed = |n: usize| "typed ".repeat(n);
        for lead in 200..260 {
            let lead = "x".repeat(lead % 6) + &typed(lead);
            for text in [
                format!("{lead}{}{}", paste(200), typed(20)),
                format!("{lead}{}{}", paste(1), typed(200)),
                format!("{lead}{}{}{}{}", paste(200), typed(9), paste(9), typed(9)),
                format!("{lead}{}{}{}", typed(60), paste(200), typed(9)),
                format!("{}{}{}", typed(9), paste(200), lead),
            ] {
                let line = user_line(&text, "s1", "2026-11-01T10:00:00Z", "/w");
                let entry = crate::transcript::parse_line(&line).unwrap();
                let got = clean(&entry.text);
                assert!(!got.contains('Q'), "{text}\n\n{got}");
                assert!(got.starts_with(&text[..20]), "{got}");
                assert!(got.ends_with(&typed(9).trim()), "{got}");
            }
        }
    }

    #[test]
    fn a_sentence_inside_quotation_marks_is_somebody_elses() {
        let own = "Я такого правила не ставил.";
        for (open, close) in [
            ("\"", "\""),
            ("«", "»"),
            ("“", "”"),
            ("„", "“"),
            ("「", "」"),
        ] {
            assert_eq!(
                sentences(&format!(
                    "{open}But our rule says it: the app never opens the camera by itself. The \
                     question was closed as a no.{close}\n{own}"
                )),
                [own],
                "{open}{close}"
            );
        }
        assert_eq!(
            sentences("「永远不要直接提交到主分支。」\n我不同意他的说法。"),
            ["我不同意他的说法。"]
        );
        // A quoted word or label is part of the user's own sentence, and
        // neither an apostrophe nor a mark never closed quotes anything.
        for own in [
            "Always put \"Reviewed by\" at the end.",
            "\"Beta\" goes into every page title.",
            "Don't touch the users' files, it's never worth it.",
            "The 5\" screen must always stay at 60\" from the door.",
            "\"Never deploy on a Friday.",
            "\"베타\"는 모든 페이지 제목에 항상 넣어 주세요.",
        ] {
            assert_eq!(sentences(own), [own]);
        }
    }

    #[test]
    fn a_line_long_enough_and_not_code_or_a_question_is_kept_in_any_language() {
        assert!(keep("всегда отвечай мне по-русски"));
        assert!(keep("Never push straight to main."));
        assert!(
            keep("отвечай мне по-русски пожалуйста"),
            "no word marks a rule any more: the gate reads the meaning"
        );
        assert!(keep("Antworte mir immer in kurzen Absätzen."));
        assert!(keep("Nunca hagas commit directamente en la rama main."));
        assert!(keep("لا تستخدم مكتبات خارجية لتحليل التواريخ."));
        assert!(
            keep("永远不要直接提交到 main 分支。"),
            "Chinese has no spaces"
        );
        assert!(keep("日付の解析に外部ライブラリを使わないでください。"));
        assert!(!keep("всегда по-русски"), "three words");
        assert!(!keep("好的继续"), "two words, in characters");
        assert!(!keep("はい、続けて"), "three words, in characters");
        assert!(!keep("use foo() => bar(); always"), "code");
        assert!(!keep("why did the build break again today?"), "a question");
        assert!(
            !keep("should we always run the tests first?"),
            "a question, whatever its words"
        );
        assert!(!keep("为什么测试又失败了？"));
        assert!(!keep("لماذا يفشل الاختبار مرة أخرى؟"));
    }

    #[test]
    fn a_question_is_known_by_its_mark_in_any_script() {
        assert!(is_question("always use pnpm?"));
        assert!(is_question("为什么测试又失败了？"));
        assert!(is_question("هل انتهى الاستيراد؟"));
        assert!(is_question("¿Por qué vuelve a fallar el test"));
        assert!(!is_question("always use pnpm"));
        // Without a mark it is the gate's to judge, in this language as in any.
        assert!(!is_question("Как будто ты не слышал"));
    }

    #[test]
    fn chinese_and_japanese_sentences_end_without_a_space() {
        assert_eq!(
            split("总是用中文回答。不要推送到主分支！好吗？"),
            vec!["总是用中文回答。", "不要推送到主分支！", "好吗？"]
        );
        assert_eq!(
            split("هل انتهى؟ نعم، تابع؛ 不要；好"),
            vec!["هل انتهى؟", "نعم، تابع", "不要", "好"]
        );
    }

    #[test]
    fn the_gate_keeps_what_lies_toward_the_rules() {
        let gate = Gate::new(&|t: &[String]| {
            Ok(t.iter()
                .map(|t| match RULE_LIKE.contains(&t.as_str()) {
                    true => vec![1.0, 0.0, 0.0],
                    false => vec![0.0, 1.0, 0.0],
                })
                .collect())
        })
        .unwrap();
        assert!(gate.admits(&[1.0, 0.0, 0.0]));
        assert!(!gate.admits(&[0.0, 1.0, 0.0]));
        assert!(gate.admits(&[0.0, 0.0, 1.0]), "neither way: kept");
        assert!(Gate::default().admits(&[0.0, 1.0, 0.0]), "empty: keeps all");
    }

    #[test]
    fn a_line_the_gate_turns_away_is_not_kept_nor_embedded_again() {
        let run = |gate: &Gate| {
            let b = Bench::new(&[
                ("ok go on with it", at(0.0)),
                ("ok go on with that", at(deg(0.95))),
            ]);
            let (mut seen, embedded) = (Vec::new(), AtomicUsize::new(0));
            for (text, session, said_at) in [
                ("ok go on with it", "s1", 1000),
                ("ok go on with that", "s2", 2000),
            ] {
                let said = Said {
                    project: "/w".into(),
                    session: session.into(),
                    said_at,
                    text: text.into(),
                    message: text.into(),
                    source_ref: format!("transcript:/{session}#{said_at}"),
                };
                let embed = |t: &[String]| {
                    embedded.fetch_add(t.len(), Ordering::SeqCst);
                    Ok(t.iter().map(|t| b.vectors[t].clone()).collect())
                };
                // Offered twice, as a stretch whose batch still waits is.
                for _ in 0..2 {
                    seen.extend(
                        observe(&b.store, &embed, gate, None, std::slice::from_ref(&said)).unwrap(),
                    );
                }
            }
            (seen, embedded.into_inner(), b.rules().len())
        };
        // Both lines lie against the gate's way.
        let gate = Gate {
            toward_rules: vec![-1.0, 0.0, 0.0],
            ..Gate::default()
        };
        assert_eq!(run(&gate), (vec![Seen::NotARule; 4], 2, 0));
        assert_eq!(
            run(&Gate::default()),
            (
                vec![Seen::New, Seen::Again, retold(false, 0), Seen::Again],
                2,
                1
            ),
            "without the gate the second is a re-telling"
        );
    }

    fn user_line(text: &str, session: &str, at: &str, cwd: &str) -> String {
        serde_json::json!({
            "type": "user", "uuid": format!("u-{at}"), "sessionId": session, "timestamp": at,
            "cwd": cwd, "message": {"role": "user", "content": text},
        })
        .to_string()
    }

    fn agent_line(text: &str) -> String {
        agent_line_at(text, "2026-11-01T09:00:00Z")
    }

    fn agent_line_at(text: &str, at: &str) -> String {
        serde_json::json!({
            "type": "assistant", "uuid": "a1", "sessionId": "s1", "timestamp": at,
            "message": {"role": "assistant", "content": [{"type": "text", "text": text}]},
        })
        .to_string()
    }

    #[test]
    fn a_typed_turn_gives_its_sentences_and_where_they_were_said() {
        let cwd = std::env::temp_dir();
        let line = user_line(
            "всегда отвечай мне по-русски. ok",
            "s1",
            "2026-11-01T10:00:05Z",
            &cwd.to_string_lossy(),
        );
        let e = crate::transcript::parse_line(&line).unwrap();
        let said = said_in(&e, "/t.jsonl", 42, &Moves::default());
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].text, "всегда отвечай мне по-русски.");
        assert_eq!(said[0].session, "s1");
        assert_eq!(said[0].source_ref, "transcript:/t.jsonl#42");
        assert_eq!(
            said[0].project,
            crate::project::resolve_str(&cwd.to_string_lossy())
        );
        assert_eq!(said[0].said_at % 60, 5);
        let summary = line.replace(
            "\"type\":\"user\"",
            "\"type\":\"user\",\"isCompactSummary\":true",
        );
        let e = crate::transcript::parse_line(&summary).unwrap();
        assert!(
            said_in(&e, "/t.jsonl", 42, &Moves::default()).is_empty(),
            "nobody typed a summary"
        );

        // Words nobody typed at the keyboard: a script's prompt (`claude -p`,
        // the Agent SDK) and a suggestion the model wrote and the user took.
        let marked = |fields: &str| {
            let line = line.replacen('{', &format!("{{{fields},"), 1);
            said_in(
                &crate::transcript::parse_line(&line).unwrap(),
                "/t.jsonl",
                42,
                &Moves::default(),
            )
        };
        assert!(marked(r#""promptSource":"sdk","entrypoint":"sdk-cli""#).is_empty());
        assert!(marked(r#""promptSource":"suggestion_accepted""#).is_empty());
        assert!(
            marked(r#""entrypoint":"sdk-cli""#).is_empty(),
            "an older script line"
        );
        assert_eq!(
            marked(r#""promptSource":"typed","entrypoint":"cli""#).len(),
            1
        );
        assert_eq!(
            marked(r#""promptSource":"queued","entrypoint":"cli""#).len(),
            1,
            "typed while the agent was still working"
        );
        assert_eq!(
            marked(r#""promptSource":"typed","entrypoint":"sdk-cli""#).len(),
            1,
            "a front end on the SDK that says a person typed it"
        );

        // A report handed back on the user's side, and a turn opening a tag
        // no person types, each with sentences that would otherwise be kept.
        let typed = crate::transcript::parse_line(&line).unwrap();
        let mut report = typed.clone();
        report.is_report = true;
        assert!(said_in(&report, "/t.jsonl", 42, &Moves::default()).is_empty());
        let mut tagged = typed;
        tagged.text = "<hook_prompt id=1>always use pnpm for every install".into();
        assert!(!sentences(&tagged.text).is_empty());
        assert!(said_in(&tagged, "/t.jsonl", 42, &Moves::default()).is_empty());
    }

    /// Code left open inside a paste ends with the paste: what it hides is
    /// not what was typed after it, and the pasted words stay pasted.
    #[test]
    fn code_left_open_in_a_paste_does_not_take_the_typed_words_with_it() {
        let code = "let x = 1;\n".repeat(20);
        for end in ["", "}", "```"] {
            let text = format!(
                "<pasted_content id=\"cd92\">\nalways deploy on Fridays before lunch\n```rust\n{code}\
                 {end}</pasted_content id=\"cd92\">\nnever push to main without asking me\n\
                 ```\n{code}```\nalways answer me in plain words"
            );
            let line = user_line(&text, "s1", "2026-11-01T10:00:05Z", "/w");
            let e = crate::transcript::parse_line(&line).unwrap();
            let said: Vec<String> = said_in(&e, "/t.jsonl", 42, &Moves::default())
                .into_iter()
                .map(|s| s.text)
                .collect();
            assert_eq!(
                said,
                [
                    "never push to main without asking me",
                    "always answer me in plain words"
                ],
                "{}",
                e.text
            );
        }
    }

    /// A paste ends at the mark with its own id, in code or out of it: the
    /// text pasted can hold another.
    #[test]
    fn a_paste_that_quotes_an_end_mark_goes_on_to_its_own() {
        let code = format!(
            "```rust\nconst END: &str = \"</pasted_content\";\n{}```",
            "let x = 1;\n".repeat(20)
        );
        for quoted in [&code, "it ends with </pasted_content> in the file"] {
            let text = format!(
                "<pasted_content id=\"cd92\">\n{quoted}\nalways deploy on Fridays before lunch\n\
                 </pasted_content id=\"cd92\">\nnever push to main without asking me\n{}",
                "ok\n".repeat(7)
            );
            let line = user_line(&text, "s1", "2026-11-01T10:00:05Z", "/w");
            let e = crate::transcript::parse_line(&line).unwrap();
            let said = said_in(&e, "/t.jsonl", 42, &Moves::default());
            let said: Vec<&str> = said.iter().map(|s| s.text.as_str()).collect();
            assert_eq!(said, ["never push to main without asking me"], "{}", e.text);
        }
    }

    /// What the decision model is shown for a line of `message`, said before
    /// in another session in the same words.
    fn shown(message: &str, line: &str) -> String {
        struct Keeps(Mutex<Vec<String>>);
        impl Voucher for Keeps {
            fn vouches(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Option<bool>> {
                Ok(None)
            }
            fn standing_rule(
                &self,
                line: &str,
                _: &str,
                message: &str,
                _: &str,
            ) -> anyhow::Result<Option<bool>> {
                self.0.lock().unwrap().push(format!("{line}|{message}"));
                Ok(Some(false))
            }
            fn describe(&self) -> String {
                "a stub".into()
            }
        }
        let b = Bench::new(&[(line, at(0.0))]);
        b.say(line, "s0", 1000, None);
        let typed = user_line(message, "s1", "2026-11-01T10:00:00Z", "/w");
        let mut said = said_in(
            &crate::transcript::parse_line(&typed).unwrap(),
            "/t.jsonl",
            0,
            &Moves::default(),
        );
        said.retain(|s| s.text == line);
        let asked = Keeps(Mutex::default());
        let embed = |t: &[String]| Ok(t.iter().map(|t| b.vectors[t].clone()).collect());
        observe(&b.store, &embed, &Gate::default(), Some(&asked), &said).unwrap();
        asked.0.into_inner().unwrap().join("\n")
    }

    #[test]
    fn a_line_is_judged_with_the_message_around_it() {
        // Another agent's answer, pasted with nothing marking the paste.
        let pasted = "вот что ответил агент из соседнего окна: Нет, сами снимки не запрещены. \
                      Открывать камеру можно только по кнопке. Так у вас и сделано.";
        let line = "Открывать камеру можно только по кнопке.";
        assert_eq!(shown(pasted, line), format!("{line}|{pasted}"));
        // A remark about one occasion, inside a longer complaint.
        let complaint =
            "опять не то. я не просил сессию про камеру трогать этот файл. верни как было";
        let line = "я не просил сессию про камеру трогать этот файл.";
        assert_eq!(shown(complaint, line), format!("{line}|{complaint}"));
    }

    #[test]
    fn neither_a_private_span_nor_a_credential_is_in_the_message_shown() {
        let line = "Always open the camera from its button.";
        let key = format!("ghp_{}", "a1B2c3D4e5".repeat(4));
        let got = shown(
            &format!("my door code is <private>4417 blue</private> and {key} is the token. {line}"),
            line,
        );
        assert!(got.contains("is the token"), "{got}");
        assert!(!got.contains("4417"), "{got}");
        assert!(!got.contains(&key), "{got}");
    }

    #[test]
    fn the_agents_last_words_before_a_line_are_its_context() {
        let dir = crate::store::scratch("delias-retell");
        let path = dir.join("t.jsonl");
        let earlier = agent_line("an older reply that is not the one");
        let last = agent_line(&format!("{} and the end of it", "x".repeat(500)));
        let user = user_line("always use pnpm here", "s1", "2026-11-01T10:00:00Z", "/w");
        let body = format!("{earlier}\n{last}\n");
        std::fs::write(&path, format!("{body}{user}\n")).unwrap();
        let at = format!("transcript:{}#{}", path.display(), body.len());
        let got = agent_before(&at, &[]).unwrap();
        assert!(got.ends_with("and the end of it"), "{got}");
        assert_eq!(got.chars().count(), CONTEXT_CHARS);
    }

    #[test]
    fn what_the_agent_said_during_a_pause_is_not_context() {
        let dir = crate::store::scratch("delias-retell");
        let path = dir.join("t.jsonl");
        let before = agent_line_at("said before the pause", "2026-11-01T09:00:00Z");
        let during = agent_line_at("the token is hunter2", "2026-11-01T09:30:00Z");
        let user = user_line("always use pnpm here", "s1", "2026-11-01T10:00:00Z", "/w");
        let body = format!("{before}\n{during}\n");
        std::fs::write(&path, format!("{body}{user}\n")).unwrap();
        let at = format!("transcript:{}#{}", path.display(), body.len());
        let ended = [(
            "2026-11-01T09:10:00Z".to_string(),
            Some("2026-11-01T09:50:00Z".to_string()),
        )];
        assert_eq!(
            agent_before(&at, &ended).as_deref(),
            Some("said before the pause")
        );
        let lasting = [("2026-11-01T08:00:00Z".to_string(), None)];
        assert_eq!(agent_before(&at, &lasting), None);
    }

    // ---- detection, with vectors chosen by hand

    struct Says {
        answer: Option<bool>,
        asked: AtomicUsize,
    }

    impl Voucher for Says {
        fn vouches(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Option<bool>> {
            Ok(None)
        }
        fn standing_rule(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
        ) -> anyhow::Result<Option<bool>> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            Ok(self.answer)
        }
        fn describe(&self) -> String {
            "a stub".into()
        }
    }

    fn says(answer: Option<bool>) -> Says {
        Says {
            answer,
            asked: AtomicUsize::new(0),
        }
    }

    struct Bench {
        store: Mutex<Store>,
        vectors: HashMap<String, Vec<f32>>,
    }

    /// A unit vector at `deg` degrees in the first plane: two of them have
    /// the cosine of the angle between.
    fn at(deg: f32) -> Vec<f32> {
        let r = deg.to_radians();
        vec![r.cos(), r.sin(), 0.0]
    }

    fn deg(cos: f32) -> f32 {
        cos.acos().to_degrees()
    }

    impl Bench {
        fn new(vectors: &[(&str, Vec<f32>)]) -> Self {
            Self {
                store: Mutex::new(Store::open(std::path::Path::new(":memory:")).unwrap()),
                vectors: vectors
                    .iter()
                    .map(|(t, v)| (t.to_string(), v.clone()))
                    .collect(),
            }
        }

        fn say(
            &self,
            text: &str,
            session: &str,
            said_at: i64,
            decider: Option<&dyn Voucher>,
        ) -> Seen {
            let said = Said {
                project: "/w".into(),
                session: session.into(),
                said_at,
                text: text.into(),
                message: text.into(),
                source_ref: format!("transcript:/{session}#{said_at}"),
            };
            let embed = |t: &[String]| Ok(t.iter().map(|t| self.vectors[t].clone()).collect());
            observe(&self.store, &embed, &Gate::default(), decider, &[said])
                .unwrap()
                .remove(0)
        }

        fn rules(&self) -> Vec<Memory> {
            self.store
                .lock()
                .unwrap()
                .rules(&View::in_project("/w"))
                .unwrap()
        }
    }

    fn retold(active: bool, merged: usize) -> Seen {
        Seen::Retold {
            asked: false,
            active,
            merged,
            covered: false,
        }
    }

    /// A sentence still on its way here when its folder moved repeats one said
    /// in that folder before, and its rule is filed where the folder is now.
    #[test]
    fn a_rule_said_again_after_a_move_is_noticed_in_the_new_place() {
        let b = Bench::new(&[
            ("always answer in Spanish", at(0.0)),
            ("answer in Spanish, always", at(deg(0.95))),
        ]);
        b.say("always answer in Spanish", "s1", 1000, None);
        let to = std::fs::canonicalize(crate::store::scratch("delias-retold")).unwrap();
        let to = to.to_string_lossy();
        b.store.lock().unwrap().relocate("/w", &to).unwrap();
        assert_eq!(
            b.say("answer in Spanish, always", "s2", 9000, None),
            retold(false, 0)
        );
        assert!(b.rules().is_empty(), "none under the old path");
        let store = b.store.lock().unwrap();
        assert_eq!(store.rules(&View::in_project(&to)).unwrap().len(), 1);
    }

    #[test]
    fn a_sentence_said_again_elsewhere_or_later_is_a_candidate() {
        let b = Bench::new(&[
            ("always answer in Spanish", at(0.0)),
            ("answer in Spanish, always", at(deg(0.89))),
            ("please always answer me in Spanish", at(-deg(0.89))),
        ]);
        assert_eq!(
            b.say("always answer in Spanish", "s1", 1000, None),
            Seen::New
        );
        // The same session an hour on: still the same conversation.
        assert_eq!(
            b.say("answer in Spanish, always", "s1", 1000 + 3600, None),
            Seen::New
        );
        assert!(b.rules().is_empty());
        // Another session: said again.
        assert_eq!(
            b.say(
                "please always answer me in Spanish",
                "s2",
                1000 + 3700,
                None
            ),
            retold(false, 0)
        );
        let rules = b.rules();
        assert_eq!(rules.len(), 1);
        // The newer wording, and where it was said.
        assert_eq!(rules[0].content, "please always answer me in Spanish");
        assert_eq!(rules[0].agent, RETOLD_CANDIDATE);
        assert_eq!(rules[0].kind, "procedural");
        assert_eq!(rules[0].said_at, Some(1000 + 3700));
        assert_eq!(rules[0].session_id.as_deref(), Some("s2"));
        assert_eq!(rules[0].source_ref.as_deref(), Some("transcript:/s2#4700"));
        assert!(
            b.store
                .lock()
                .unwrap()
                .context_for(&View::in_project("/w"), 4000)
                .unwrap()
                .is_empty(),
            "a candidate is never put in front of a session"
        );
    }

    #[test]
    fn two_hours_apart_counts_within_one_session_and_the_threshold_holds() {
        let near = -(deg(0.88) - 0.01);
        let b = Bench::new(&[
            ("never push to main directly", at(0.0)),
            ("do not push to main yourself", at(deg(0.87))),
            ("never push straight to main", at(near)),
            ("never push to main, ever", at(near)),
        ]);
        b.say("never push to main directly", "s1", 0, None);
        assert_eq!(
            b.say("do not push to main yourself", "s2", 10, None),
            Seen::New,
            "0.87"
        );
        assert_eq!(
            b.say("never push straight to main", "s1", APART - 1, None),
            Seen::New,
            "0.88, but the same session a second short of two hours"
        );
        assert_eq!(
            b.say("never push to main, ever", "s1", APART, None),
            retold(false, 0),
            "0.88, two hours on"
        );
    }

    #[test]
    fn the_same_line_read_twice_is_not_said_twice() {
        let b = Bench::new(&[("always run the tests first", at(0.0))]);
        assert_eq!(
            b.say("always run the tests first", "s1", 5, None),
            Seen::New
        );
        assert_eq!(
            b.say("always run the tests first", "s1", 5, None),
            Seen::Again
        );
        assert!(b.rules().is_empty());
    }

    /// In a team install a rule said twice is pinned as its person's.
    #[test]
    fn a_pin_is_written_in_the_persons_scope() {
        let b = Bench::new(&[
            ("always answer in English", at(0.0)),
            ("answer in English, always", at(1.0)),
        ]);
        b.store.lock().unwrap().set_person("ana").unwrap();
        b.say("always answer in English", "s1", 0, None);
        b.say("answer in English, always", "s2", 10, None);
        let rules = b.rules();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].scope.as_deref(), Some("person:ana"));
    }

    /// A rule said again lands in its own scope's pins: a pin of another,
    /// however close, is neither replaced nor counted as covering it.
    #[test]
    fn a_rule_said_again_never_touches_another_scopes_pin() {
        let b = Bench::new(&[
            ("always answer in English", at(0.0)),
            ("answer in English, always", at(1.0)),
        ]);
        let mut theirs = NewMemory::new("always answer in English");
        theirs.kind = "procedural".into();
        theirs.project = Some("/w".into());
        theirs.agent = RETOLD.into();
        theirs.scope = Some("team:core".into());
        let theirs = b
            .store
            .lock()
            .unwrap()
            .pin(theirs, &at(0.0), &[], &[])
            .unwrap();
        let yes = says(Some(true));
        b.say("always answer in English", "s1", 0, Some(&yes));
        let Seen::Retold { active, merged, .. } =
            b.say("answer in English, always", "s2", 10, Some(&yes))
        else {
            panic!("not taken as said again");
        };
        assert!(active);
        assert_eq!(merged, 0, "another scope's pin was taken as this one's");
        let st = b.store.lock().unwrap();
        assert_eq!(st.get(&theirs.id).unwrap().unwrap().status, "active");
    }

    #[test]
    fn a_rule_said_a_third_time_replaces_its_pin_with_the_newest_wording() {
        let b = Bench::new(&[
            ("always write the replies in Spanish", at(0.0)),
            ("write the replies in Spanish, always", at(5.0)),
            ("replies always in Spanish", at(8.0)),
        ]);
        b.say("always write the replies in Spanish", "s1", 0, None);
        b.say("write the replies in Spanish, always", "s2", 10, None);
        let first = b.rules();
        assert_eq!(first.len(), 1);
        assert_eq!(
            b.say("replies always in Spanish", "s3", 20, None),
            retold(false, 1)
        );
        let rules = b.rules();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].content, "replies always in Spanish");
        let old = b.store.lock().unwrap().get(&first[0].id).unwrap().unwrap();
        assert_eq!(old.status, "superseded");
        assert_eq!(old.superseded_by.as_deref(), Some(rules[0].id.as_str()));
    }

    #[test]
    fn the_decision_model_pins_a_rule_and_a_question_is_not_kept_waiting() {
        let b = Bench::new(&[
            ("always deploy to staging first", at(0.0)),
            ("deploy to staging first, always", at(5.0)),
            ("why is staging always broken?", at(90.0)),
            ("staging is always broken again?", at(95.0)),
        ]);
        let yes = says(Some(true));
        b.say("always deploy to staging first", "s1", 0, Some(&yes));
        let seen = b.say("deploy to staging first, always", "s2", 10, Some(&yes));
        assert_eq!(
            seen,
            Seen::Retold {
                asked: true,
                active: true,
                merged: 0,
                covered: false
            }
        );
        let rules = b.rules();
        assert_eq!(rules[0].agent, RETOLD);
        assert!(!crate::store::never_pushed(&rules[0].agent));

        // A question is never asked about, and is no rule: nothing waits.
        let no = says(Some(true));
        b.say("why is staging always broken?", "s1", 20, Some(&no));
        let seen = b.say("staging is always broken again?", "s2", 30, Some(&no));
        assert!(
            matches!(seen, Seen::Retold { covered: true, .. }),
            "{seen:?}"
        );
        assert_eq!(no.asked.load(Ordering::SeqCst), 0);
        assert_eq!(b.rules().len(), 1);
    }

    #[test]
    fn a_line_the_model_turns_down_is_not_kept_waiting_and_is_asked_about_when_said_again() {
        let b = Bench::new(&[
            ("use pnpm for every install", at(0.0)),
            ("use pnpm for all installs", at(5.0)),
            ("pnpm only, use it for installs", at(7.0)),
            ("only use the shared fixtures in tests", at(60.0)),
            ("use only the shared fixtures in tests", at(64.0)),
            ("in tests use the shared fixtures only", at(62.0)),
        ]);
        let yes = says(Some(true));
        let no = says(Some(false));
        b.say("use pnpm for every install", "s1", 0, Some(&yes));
        b.say("use pnpm for all installs", "s2", 10, Some(&yes));
        // Turned down, and a pin within 0.92 already says it: the pin is the
        // last rule stated, and stays exactly as it was — not re-asserted
        // with this line's time.
        let seen = b.say("pnpm only, use it for installs", "s3", 20, Some(&no));
        assert!(
            matches!(seen, Seen::Retold { covered: true, .. }),
            "{seen:?}"
        );
        let pin = b.rules().remove(0);
        assert_eq!(
            (pin.content.as_str(), pin.said_at),
            ("use pnpm for all installs", Some(10))
        );
        // Turned down, and nothing says it: not left for the user to clear.
        b.say("only use the shared fixtures in tests", "s1", 30, Some(&no));
        let seen = b.say("use only the shared fixtures in tests", "s2", 40, Some(&no));
        assert_eq!(
            seen,
            Seen::Retold {
                asked: true,
                active: false,
                merged: 0,
                covered: true
            }
        );
        assert_eq!(b.rules().len(), 1);
        // Said once more it is asked about again, and this time it is a rule.
        b.say(
            "in tests use the shared fixtures only",
            "s3",
            50,
            Some(&yes),
        );
        let rules = b.rules();
        assert_eq!(
            (rules[0].content.as_str(), rules[0].agent.as_str()),
            ("in tests use the shared fixtures only", RETOLD)
        );
    }

    #[test]
    fn a_line_the_model_does_not_answer_about_waits_and_a_no_leaves_it_waiting() {
        let b = Bench::new(&[
            ("only use the shared fixtures in tests", at(0.0)),
            ("use only the shared fixtures in tests", at(4.0)),
            ("in tests use the shared fixtures only", at(2.0)),
        ]);
        let (silent, no) = (says(None), says(Some(false)));
        b.say(
            "only use the shared fixtures in tests",
            "s1",
            0,
            Some(&silent),
        );
        b.say(
            "use only the shared fixtures in tests",
            "s2",
            10,
            Some(&silent),
        );
        b.say("in tests use the shared fixtures only", "s3", 20, Some(&no));
        let rules = b.rules();
        assert_eq!(rules.len(), 1);
        assert_eq!(
            (rules[0].content.as_str(), rules[0].agent.as_str()),
            ("use only the shared fixtures in tests", RETOLD_CANDIDATE)
        );
    }

    #[test]
    fn approving_a_candidate_makes_it_a_pin() {
        let b = Bench::new(&[
            ("always answer in Spanish", at(0.0)),
            ("answer in Spanish always", at(5.0)),
            ("answer always in Spanish", at(7.0)),
            ("in Spanish, always answer", at(6.0)),
        ]);
        b.say("always answer in Spanish", "s1", 0, None);
        b.say("answer in Spanish always", "s2", 10, None);
        let id = b.rules()[0].id.clone();
        {
            let mut st = b.store.lock().unwrap();
            assert!(st.release(&id).unwrap());
            assert_eq!(st.get(&id).unwrap().unwrap().agent, RETOLD);
            assert!(
                st.context_for(&View::in_project("/w"), 4000)
                    .unwrap()
                    .is_empty(),
                "shown in its own block, not twice"
            );
        }
        // Said again without a key: the newer words wait beside the pin,
        // which stays as the user approved it.
        assert_eq!(
            b.say("answer always in Spanish", "s3", 20, None),
            retold(false, 0)
        );
        // And again: that candidate takes the newest words, the pin still not.
        assert_eq!(
            b.say("in Spanish, always answer", "s4", 30, None),
            retold(false, 1)
        );
        let shown = |b: &Bench| -> Vec<String> {
            b.rules()
                .into_iter()
                .filter(|m| m.agent == RETOLD)
                .map(|m| m.content)
                .collect()
        };
        assert_eq!(b.rules().len(), 2);
        assert_eq!(shown(&b), vec!["answer in Spanish always"]);

        // Approving the newest wording takes the pin's place; a pin just
        // under SAME_PIN of it is another rule and stays.
        let candidate = b.rules()[0].id.clone();
        let other = {
            let mut new = NewMemory::new("a different rule close by");
            new.project = Some("/w".into());
            new.agent = RETOLD.into();
            let mut st = b.store.lock().unwrap();
            st.pin(new, &at(6.0 + deg(SAME_PIN - 0.01)), &[], &[])
                .unwrap()
                .id
        };
        assert!(b.store.lock().unwrap().release(&candidate).unwrap());
        let mut shown = shown(&b);
        shown.sort();
        assert_eq!(
            shown,
            vec!["a different rule close by", "in Spanish, always answer"]
        );
        let old = b.store.lock().unwrap().get(&id).unwrap().unwrap();
        assert_eq!(old.status, "superseded");
        assert_eq!(old.superseded_by.as_deref(), Some(candidate.as_str()));
        assert_eq!(
            b.store.lock().unwrap().get(&other).unwrap().unwrap().status,
            "active"
        );
    }

    #[test]
    fn a_discarded_session_is_neither_kept_nor_compared() {
        let b = Bench::new(&[
            ("always answer in Spanish", at(0.0)),
            ("answer in Spanish always", at(5.0)),
        ]);
        b.say("always answer in Spanish", "s1", 0, None);
        b.store.lock().unwrap().forget_session("s1").unwrap();
        assert_eq!(b.say("answer in Spanish always", "s2", 10, None), Seen::New);
        assert_eq!(
            b.say("always answer in Spanish", "s1", 20, None),
            Seen::Again
        );
    }

    #[test]
    fn a_no_record_session_is_neither_kept_nor_compared() {
        let b = Bench::new(&[
            ("always answer in Spanish", at(0.0)),
            ("answer in Spanish always", at(5.0)),
        ]);
        b.store
            .lock()
            .unwrap()
            .set_session_mode("s1", crate::mode::Choice::Off)
            .unwrap();
        let now = crate::store::now();
        assert_eq!(
            b.say("always answer in Spanish", "s1", now, None),
            Seen::Again
        );
        assert_eq!(
            b.say("answer in Spanish always", "s2", now + 10, None),
            Seen::New
        );
    }

    /// A switch to no-record decides only what comes after it: a line said
    /// before it is kept, though the session keeps nothing now.
    #[test]
    fn a_line_said_before_a_switch_to_no_record_is_kept() {
        let b = Bench::new(&[("always answer in Spanish", at(0.0))]);
        b.store
            .lock()
            .unwrap()
            .set_session_mode("s1", crate::mode::Choice::Off)
            .unwrap();
        assert_eq!(
            b.say(
                "always answer in Spanish",
                "s1",
                crate::store::now() - 60,
                None
            ),
            Seen::New
        );
    }

    /// Times here are whole seconds: a line said in the second of a switch
    /// to no-record counts as said while it kept nothing.
    #[test]
    fn a_line_in_the_second_of_a_switch_to_no_record_is_not_kept() {
        let b = Bench::new(&[("always answer in Spanish", at(0.0))]);
        let switch = |c| {
            b.store.lock().unwrap().set_session_mode("s1", c).unwrap();
        };
        // Far enough from the second's end that the switch falls inside it.
        if crate::store::now_ms() % 1000 > 900 {
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        let second = crate::store::now();
        switch(crate::mode::Choice::Off);
        std::thread::sleep(std::time::Duration::from_millis(1100));
        switch(crate::mode::Choice::Personal);
        assert_eq!(
            b.say("always answer in Spanish", "s1", second, None),
            Seen::Again
        );
    }

    /// A line said while the session kept nothing is not kept once it
    /// records again: a waiting stretch is read after the switch back.
    #[test]
    fn a_line_said_while_off_is_not_kept_once_recording_resumes() {
        let b = Bench::new(&[
            ("always answer in Spanish", at(0.0)),
            ("answer in Spanish always", at(5.0)),
        ]);
        let switch = |c| {
            b.store.lock().unwrap().set_session_mode("s1", c).unwrap();
        };
        switch(crate::mode::Choice::Off);
        // Into the next whole second, as transcript times are read here.
        let ms = crate::store::now_ms();
        std::thread::sleep(std::time::Duration::from_millis(
            (1000 - ms % 1000 + 5) as u64,
        ));
        let said_at = crate::store::now();
        std::thread::sleep(std::time::Duration::from_millis(5));
        switch(crate::mode::Choice::Personal);
        assert_eq!(
            b.say("always answer in Spanish", "s1", said_at, None),
            Seen::Again
        );
        assert_eq!(
            b.say("answer in Spanish always", "s2", said_at + 10, None),
            Seen::New,
            "nothing kept to repeat"
        );
    }

    /// "Don't record this: …" is read and kept before the agent's tool call
    /// switches the session off. The switch, logged from the prompt, takes
    /// back the sentence with its vector and the candidate written from it,
    /// and what that candidate replaced is current again; a line said
    /// before the prompt stays.
    #[test]
    fn the_agents_late_switch_to_off_takes_back_what_was_kept_from_its_line() {
        let b = Bench::new(&[
            ("always answer in Spanish", at(0.0)),
            ("answer in Spanish always", at(5.0)),
            ("keep the tests green", at(90.0)),
        ]);
        let now = crate::store::now();
        b.say("always answer in Spanish", "s2", now - 300, None);
        b.say("answer in Spanish always", "s3", now - 200, None);
        let shelf = View::exactly(Some("/w".into()));
        let rules = || b.store.lock().unwrap().rules(&shelf).unwrap();
        let first = rules();
        assert_eq!(first.len(), 1, "a candidate from s3");
        assert_eq!(
            b.say("keep the tests green", "s1", now - 60, None),
            Seen::New
        );
        b.store.lock().unwrap().note_prompt("s1").unwrap();
        assert!(matches!(
            b.say("always answer in Spanish", "s1", now, None),
            Seen::Retold { merged: 1, .. }
        ));
        let off = rules();
        assert_eq!(off.len(), 1);
        assert_eq!(off[0].session_id.as_deref(), Some("s1"));

        b.store
            .lock()
            .unwrap()
            .set_session_mode_by_agent("s1", crate::mode::Choice::Off)
            .unwrap();
        let st = b.store.lock().unwrap();
        assert!(
            !st.has_sentence("s1", now, "always answer in Spanish")
                .unwrap()
        );
        assert!(
            st.has_sentence("s1", now - 60, "keep the tests green")
                .unwrap()
        );
        assert!(
            st.get(&off[0].id).unwrap().is_none(),
            "its candidate is kept"
        );
        let back = st.rules(&shelf).unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].id, first[0].id, "what it replaced is not back");
    }

    /// A switch to off landing while a line is embedded: it is not kept.
    #[test]
    fn a_switch_to_off_while_a_line_is_embedded_keeps_nothing() {
        let b = Bench::new(&[("always answer in Spanish", at(0.0))]);
        // A second ahead, so the switch made during the call is never after it.
        let now = crate::store::now() + 1;
        let embed = |t: &[String]| {
            b.store
                .lock()
                .unwrap()
                .set_session_mode("s1", crate::mode::Choice::Off)
                .unwrap();
            Ok(t.iter().map(|t| b.vectors[t].clone()).collect())
        };
        let said = Said {
            project: "/w".into(),
            session: "s1".into(),
            said_at: now,
            text: "always answer in Spanish".into(),
            message: "always answer in Spanish".into(),
            source_ref: format!("transcript:/s1#{now}"),
        };
        assert_eq!(
            observe(&b.store, &embed, &Gate::default(), None, &[said]).unwrap(),
            vec![Seen::Again]
        );
        assert!(
            !b.store
                .lock()
                .unwrap()
                .has_sentence("s1", now, "always answer in Spanish")
                .unwrap()
        );
    }

    /// A switch to off landing while the decision model is asked about a
    /// re-telling: nothing is pinned from it.
    #[test]
    fn a_switch_to_off_while_the_model_is_asked_pins_nothing() {
        struct SwitchesOff<'a>(&'a Mutex<Store>);
        impl Voucher for SwitchesOff<'_> {
            fn vouches(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Option<bool>> {
                Ok(None)
            }
            fn standing_rule(
                &self,
                _: &str,
                _: &str,
                _: &str,
                _: &str,
            ) -> anyhow::Result<Option<bool>> {
                self.0
                    .lock()
                    .unwrap()
                    .set_session_mode("s1", crate::mode::Choice::Off)
                    .unwrap();
                Ok(Some(true))
            }
            fn describe(&self) -> String {
                "a stub".into()
            }
        }
        let b = Bench::new(&[
            ("always answer in Spanish", at(0.0)),
            ("answer in Spanish always", at(5.0)),
        ]);
        // Ahead of the wait, so the switch made during the call is never after it.
        let now = crate::store::now() + DECIDE_AFTER_SECS + 1;
        b.say("always answer in Spanish", "s2", now - 300, None);
        let decider = SwitchesOff(&b.store);
        assert_eq!(
            b.say("answer in Spanish always", "s1", now, Some(&decider)),
            Seen::Again
        );
        let shelf = View::exactly(Some("/w".into()));
        assert!(b.store.lock().unwrap().rules(&shelf).unwrap().is_empty());
    }

    /// "Don't record this: …" repeating an earlier sentence is not sent to the
    /// decision model before the agent's switch to off lands.
    #[test]
    fn a_line_waits_for_a_switch_to_off_before_the_model_is_asked() {
        struct Counts(std::sync::atomic::AtomicUsize);
        impl Voucher for Counts {
            fn vouches(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Option<bool>> {
                Ok(None)
            }
            fn standing_rule(
                &self,
                _: &str,
                _: &str,
                _: &str,
                _: &str,
            ) -> anyhow::Result<Option<bool>> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(Some(true))
            }
            fn describe(&self) -> String {
                "a stub".into()
            }
        }
        let b = Bench::new(&[
            ("always answer in Spanish", at(0.0)),
            ("answer in Spanish always", at(5.0)),
        ]);
        let now = crate::store::now() + 1;
        b.say("always answer in Spanish", "s2", now - 300, None);
        let decider = Counts(Default::default());
        let seen = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(300));
                b.store
                    .lock()
                    .unwrap()
                    .set_session_mode("s1", crate::mode::Choice::Off)
                    .unwrap();
            });
            b.say("answer in Spanish always", "s1", now, Some(&decider))
        });
        assert_eq!(seen, Seen::Again);
        assert_eq!(decider.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// A sentence said while its session kept nothing is never repeated,
    /// however it came to be kept.
    #[test]
    fn a_sentence_said_while_off_is_never_said_before() {
        let b = Bench::new(&[]);
        let mut st = b.store.lock().unwrap();
        st.set_session_mode("s1", crate::mode::Choice::Off).unwrap();
        let now = crate::store::now();
        st.add_sentence(
            "/w",
            "s1",
            now + 1,
            "always answer in Spanish",
            &at(0.0),
            None,
        )
        .unwrap();
        assert!(
            st.said_before("/w", "s2", now + 60, &at(0.0), 0.5, 30)
                .unwrap()
                .is_none()
        );
    }

    // ---- the user's latest word wins

    #[test]
    fn a_reversed_rule_without_a_key_waits_and_replaces_its_pin_once_approved() {
        let b = Bench::new(&[
            ("never push to main directly", at(0.0)),
            ("never push to main directly, ever", at(3.0)),
            // e5 scores this reversal 0.952 against the first.
            ("always push to main directly", at(deg(0.952))),
        ]);
        b.say("never push to main directly", "s1", 0, None);
        b.say("never push to main directly, ever", "s2", 10, None);
        let id = b.rules()[0].id.clone();
        assert!(b.store.lock().unwrap().release(&id).unwrap());
        // One sentence typed without a key does not rewrite an approved pin.
        assert_eq!(
            b.say("always push to main directly", "s3", 20, None),
            retold(false, 0)
        );
        let rules = b.rules();
        assert_eq!(rules.len(), 2);
        assert_eq!(
            (rules[0].content.as_str(), rules[0].agent.as_str()),
            ("always push to main directly", RETOLD_CANDIDATE)
        );
        assert_eq!(
            (rules[1].id.as_str(), rules[1].agent.as_str()),
            (id.as_str(), RETOLD),
            "the pin the user approved is still the one shown"
        );
        // Approved, the newest word replaces it: never two pins saying
        // opposite things.
        let candidate = rules[0].id.clone();
        assert!(b.store.lock().unwrap().release(&candidate).unwrap());
        let rules = b.rules();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].content, "always push to main directly");
        assert_eq!(rules[0].agent, RETOLD);
        assert_eq!(rules[0].said_at, Some(20));
        assert_eq!(rules[0].session_id.as_deref(), Some("s3"));
        assert_eq!(rules[0].source_ref.as_deref(), Some("transcript:/s3#20"));
        let old = b.store.lock().unwrap().get(&id).unwrap().unwrap();
        assert_eq!(old.status, "superseded");
    }

    #[test]
    fn a_rule_forgotten_is_known_through_the_sentence_it_repeats() {
        // The new line is 0.89 from the earlier sentence, 0.865 from the
        // forgotten pin: only the earlier sentence's vector finds the pin.
        let b = Bench::new(&[
            ("stop breaking the tests again", at(0.0)),
            ("you broke the tests again, stop it", at(3.0)),
            ("tests broken again, stop that now", at(-deg(0.89))),
        ]);
        b.say("stop breaking the tests again", "s1", 0, None);
        b.say("you broke the tests again, stop it", "s2", 10, None);
        let id = b.rules()[0].id.clone();
        assert!(b.store.lock().unwrap().forget(&id, false).unwrap());
        assert_eq!(
            b.say("tests broken again, stop that now", "s3", 20, None),
            Seen::Forgotten
        );
        assert!(b.rules().is_empty());
    }

    #[test]
    fn the_newest_wording_is_pinned_even_when_the_older_one_is_shorter() {
        let b = Bench::new(&[
            ("never push to main", at(0.0)),
            (
                "always push straight to main, that is fine now",
                at(deg(0.9)),
            ),
        ]);
        let yes = says(Some(true));
        b.say("never push to main", "s1", 0, Some(&yes));
        b.say(
            "always push straight to main, that is fine now",
            "s2",
            10,
            Some(&yes),
        );
        let rules = b.rules();
        assert_eq!(rules.len(), 1);
        assert_eq!(
            rules[0].content,
            "always push straight to main, that is fine now"
        );
        assert_eq!(rules[0].source_ref.as_deref(), Some("transcript:/s2#10"));
    }

    #[test]
    fn a_reversal_just_under_the_pin_threshold_still_replaces_the_pin_it_repeats() {
        let b = Bench::new(&[
            ("always run the linter before pushing", at(-2.0)),
            ("always run the linter before you push", at(0.0)),
            ("never run the linter before pushing", at(deg(0.91))),
        ]);
        let yes = says(Some(true));
        b.say("always run the linter before pushing", "s1", 0, Some(&yes));
        b.say(
            "always run the linter before you push",
            "s2",
            10,
            Some(&yes),
        );
        assert_eq!(
            b.rules()[0].content,
            "always run the linter before you push"
        );
        // 0.91 to the pin: under 0.92, but it repeats the pin's own sentence.
        b.say("never run the linter before pushing", "s3", 20, Some(&yes));
        let rules = b.rules();
        assert_eq!(rules.len(), 1, "{rules:?}");
        assert_eq!(rules[0].content, "never run the linter before pushing");
    }

    /// Approve the waiting re-telling `text` and return what is shown after.
    fn approve(b: &Bench, text: &str) -> Vec<Memory> {
        let id = b
            .rules()
            .into_iter()
            .find(|r| r.content == text && r.agent == RETOLD_CANDIDATE)
            .unwrap()
            .id;
        assert!(b.store.lock().unwrap().release(&id).unwrap());
        assert_eq!(
            b.store
                .lock()
                .unwrap()
                .meta_get(&format!("retold_near:{id}"))
                .unwrap(),
            None,
            "the record goes with the approval"
        );
        b.rules()
    }

    #[test]
    fn approving_a_reversal_just_under_the_pin_threshold_replaces_the_pin_it_repeats() {
        let b = Bench::new(&[
            ("always run the linter before pushing", at(-2.0)),
            ("always run the linter before you push", at(0.0)),
            ("never run the linter before pushing", at(deg(0.91))),
        ]);
        b.say("always run the linter before pushing", "s1", 0, None);
        b.say("always run the linter before you push", "s2", 10, None);
        let rules = approve(&b, "always run the linter before you push");
        assert_eq!(rules.len(), 1, "{rules:?}");
        assert_eq!(rules[0].agent, RETOLD);
        // 0.91 to the pin: under 0.92, but it repeats the pin's own sentence.
        assert_eq!(
            b.say("never run the linter before pushing", "s3", 20, None),
            retold(false, 0)
        );
        assert_eq!(b.rules().len(), 2, "the pin stays shown until approved");
        let rules = approve(&b, "never run the linter before pushing");
        assert_eq!(rules.len(), 1, "{rules:?}");
        assert_eq!(rules[0].content, "never run the linter before pushing");
        assert_eq!(rules[0].agent, RETOLD);
    }

    #[test]
    fn a_reversal_said_a_third_time_still_replaces_the_pin_once_approved() {
        let b = Bench::new(&[
            ("always run the linter before pushing", at(-2.0)),
            ("always run the linter before you push", at(0.0)),
            ("never run the linter before pushing", at(deg(0.91))),
            // 0.887 to the pin: under SAME_PIN of it, and the sentence it
            // repeats is the waiting reversal, not the pin's own.
            ("no linter before pushing, never", at(deg(0.91) + 3.0)),
        ]);
        b.say("always run the linter before pushing", "s1", 0, None);
        b.say("always run the linter before you push", "s2", 10, None);
        approve(&b, "always run the linter before you push");
        b.say("never run the linter before pushing", "s3", 20, None);
        let first = b
            .rules()
            .into_iter()
            .find(|r| r.agent == RETOLD_CANDIDATE)
            .unwrap()
            .id;
        assert_eq!(
            b.say("no linter before pushing, never", "s4", 30, None),
            retold(false, 1)
        );
        assert!(
            b.store
                .lock()
                .unwrap()
                .meta_get(&format!("retold_near:{first}"))
                .unwrap()
                .is_some(),
            "a replaced candidate keeps its record, for a discard to give back"
        );
        let rules = approve(&b, "no linter before pushing, never");
        assert_eq!(rules.len(), 1, "{rules:?}");
        assert_eq!(rules[0].content, "no linter before pushing, never");
    }

    /// The linter pin approved and a reversal of it waiting, which re-words
    /// the pin only through the sentence it repeats (0.91, under SAME_PIN).
    fn linter_reversal_waiting(b: &Bench) -> String {
        b.say("always run the linter before pushing", "s1", 0, None);
        b.say("always run the linter before you push", "s2", 10, None);
        approve(b, "always run the linter before you push");
        b.say("never run the linter before pushing", "s3", 20, None);
        b.rules()
            .into_iter()
            .find(|r| r.agent == RETOLD_CANDIDATE)
            .unwrap()
            .id
    }

    fn linter_bench() -> Bench {
        Bench::new(&[
            ("always run the linter before pushing", at(-2.0)),
            ("always run the linter before you push", at(0.0)),
            ("never run the linter before pushing", at(deg(0.91))),
            ("no linter before pushing, never", at(deg(0.91) + 3.0)),
            ("always run the linter before a push", at(-1.0)),
        ])
    }

    #[test]
    fn a_waiting_reversal_admitted_with_a_key_takes_the_pin_it_re_words() {
        let b = linter_bench();
        linter_reversal_waiting(&b);
        let pin = b
            .rules()
            .into_iter()
            .find(|r| r.agent == RETOLD)
            .unwrap()
            .id;
        // Close to the waiting reversal only; the model reads it as a rule.
        let yes = says(Some(true));
        assert!(matches!(
            b.say("no linter before pushing, never", "s4", 30, Some(&yes)),
            Seen::Retold {
                active: true,
                merged: 1,
                ..
            }
        ));
        let rules = b.rules();
        assert_eq!(rules.len(), 1, "{rules:?}");
        assert_eq!(
            (rules[0].content.as_str(), rules[0].agent.as_str()),
            ("no linter before pushing, never", RETOLD)
        );
        let old = b.store.lock().unwrap().get(&pin).unwrap().unwrap();
        assert_eq!(old.superseded_by.as_deref(), Some(rules[0].id.as_str()));
    }

    #[test]
    fn a_waiting_reversal_follows_its_pin_when_a_key_replaces_it() {
        let b = linter_bench();
        linter_reversal_waiting(&b);
        // Re-asserted with a key: close to the pin, not to the reversal.
        let yes = says(Some(true));
        b.say("always run the linter before a push", "s4", 30, Some(&yes));
        assert_eq!(b.rules().len(), 2);
        let rules = approve(&b, "never run the linter before pushing");
        assert_eq!(rules.len(), 1, "{rules:?}");
        assert_eq!(rules[0].content, "never run the linter before pushing");
    }

    #[test]
    fn discarding_the_branch_that_replaced_a_candidate_gives_back_its_record() {
        let b = linter_bench();
        linter_reversal_waiting(&b);
        b.say("no linter before pushing, never", "s4", 30, None);
        let (_, restored) = b.store.lock().unwrap().forget_session("s4").unwrap();
        assert_eq!(restored, 1);
        let rules = approve(&b, "never run the linter before pushing");
        assert_eq!(rules.len(), 1, "{rules:?}");
        assert_eq!(rules[0].content, "never run the linter before pushing");
    }

    #[test]
    fn approving_leaves_a_pin_moved_to_another_project_alone() {
        let b = linter_bench();
        linter_reversal_waiting(&b);
        let pin = b
            .rules()
            .into_iter()
            .find(|r| r.agent == RETOLD)
            .unwrap()
            .id;
        assert!(b.store.lock().unwrap().move_to(&pin, Some("/x")).unwrap());
        approve(&b, "never run the linter before pushing");
        let moved = b.store.lock().unwrap().get(&pin).unwrap().unwrap();
        assert_eq!(moved.status, "active");
    }

    #[test]
    fn forgetting_a_waiting_reversal_drops_its_record() {
        for hard in [false, true] {
            let b = Bench::new(&[
                ("always run the linter before pushing", at(-2.0)),
                ("always run the linter before you push", at(0.0)),
                ("never run the linter before pushing", at(deg(0.91))),
            ]);
            b.say("always run the linter before pushing", "s1", 0, None);
            b.say("always run the linter before you push", "s2", 10, None);
            approve(&b, "always run the linter before you push");
            b.say("never run the linter before pushing", "s3", 20, None);
            let id = b
                .rules()
                .into_iter()
                .find(|r| r.agent == RETOLD_CANDIDATE)
                .unwrap()
                .id;
            let key = format!("retold_near:{id}");
            let mut st = b.store.lock().unwrap();
            assert!(st.meta_get(&key).unwrap().is_some());
            assert!(st.forget(&id, hard).unwrap());
            assert_eq!(st.meta_get(&key).unwrap(), None, "hard: {hard}");
        }
    }

    #[test]
    fn a_forgotten_rule_does_not_come_back() {
        let b = Bench::new(&[
            ("stop breaking the tests again", at(0.0)),
            ("you broke the tests again, stop it", at(3.0)),
            ("again you broke the tests, stop", at(5.0)),
            ("the tests again, you broke them, stop", at(4.0)),
            ("always answer in Spanish", at(90.0)),
            ("answer in Spanish always", at(93.0)),
            ("answer always in Spanish", at(95.0)),
        ]);
        let yes = says(Some(true));
        b.say("stop breaking the tests again", "s1", 0, None);
        b.say("you broke the tests again, stop it", "s2", 10, None);
        let id = b.rules()[0].id.clone();
        assert!(b.store.lock().unwrap().forget(&id, false).unwrap());
        assert_eq!(
            b.say("again you broke the tests, stop", "s3", 20, Some(&yes)),
            Seen::Forgotten
        );
        assert!(b.rules().is_empty());
        assert_eq!(yes.asked.load(Ordering::SeqCst), 0, "nothing is asked");
        // Deleted outright, it may be noticed again.
        assert!(b.store.lock().unwrap().forget(&id, true).unwrap());
        assert_eq!(
            b.say("the tests again, you broke them, stop", "s7", 25, None),
            retold(false, 0)
        );
        let again = b.rules().remove(0).id;
        assert!(b.store.lock().unwrap().forget(&again, true).unwrap());

        // Dropping a session is not forgetting a rule: what it said goes,
        // and the rule can be noticed again from what is left.
        b.say("always answer in Spanish", "s4", 30, None);
        b.say("answer in Spanish always", "s5", 40, None);
        b.store.lock().unwrap().forget_session("s5").unwrap();
        assert!(b.rules().is_empty());
        assert_eq!(
            b.say("answer always in Spanish", "s6", 50, None),
            retold(false, 0)
        );
        assert_eq!(b.rules()[0].content, "answer always in Spanish");
    }

    #[test]
    fn a_question_or_no_answer_leaves_a_pin_as_it_was() {
        let b = Bench::new(&[
            ("always deploy to staging first", at(0.0)),
            ("deploy to staging first, always", at(3.0)),
            ("do we always deploy to staging first?", at(5.0)),
            ("always deploy to staging first please", at(6.0)),
        ]);
        let yes = says(Some(true));
        b.say("always deploy to staging first", "s1", 0, Some(&yes));
        b.say("deploy to staging first, always", "s2", 10, Some(&yes));
        let covered = |seen: Seen| matches!(seen, Seen::Retold { covered: true, .. });
        // Without a key a question would otherwise wait beside the pin.
        assert!(covered(b.say(
            "do we always deploy to staging first?",
            "s3",
            20,
            None
        )));
        // The model not answering is not the model saying no — or yes.
        let silent = says(None);
        assert!(covered(b.say(
            "always deploy to staging first please",
            "s4",
            30,
            Some(&silent)
        )));
        assert_eq!(silent.asked.load(Ordering::SeqCst), 1);
        let rules = b.rules();
        assert_eq!(rules.len(), 1);
        assert_eq!(
            (rules[0].content.as_str(), rules[0].agent.as_str()),
            ("deploy to staging first, always", RETOLD)
        );
    }
}
