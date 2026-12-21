//! Finding memories: by word, by meaning, and the two joined; and keeping both
//! indexes level with the rows.

use super::{COLS, ListFilter, Memory, Store, View};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Serialize, Deserialize)]
pub struct Hit {
    #[serde(flatten)]
    pub memory: Memory,
    pub score: f64,
}

/// The keyword half of a search (`Store::keyword_side`).
pub struct Words {
    hits: Vec<Hit>,
    /// The memories holding an id the question names (`Store::named`).
    named: Vec<Hit>,
    /// Set when the store holds fewer than half of the question's words
    /// (`Store::reads`): what the ids it names found, and nothing else.
    foreign: Option<Vec<Hit>>,
}

impl Store {
    /// The plan for the rows a keyword recall with this filter may return.
    pub fn explain_allowed(&self, f: &ListFilter) -> rusqlite::Result<String> {
        let (sql, args) = allowed_sql(f);
        self.explain(&sql, args)
    }

    pub fn explain_nearest(&self, view: &View) -> rusqlite::Result<String> {
        let (sql, args) = nearest_sql(view);
        self.explain(&sql, args)
    }

    /// Full-text search over active memories, ranked by bm25.
    /// Hybrid vector search arrives in M6; the signature already returns scores.
    pub fn search(&self, query: &str, f: &ListFilter) -> rusqlite::Result<Vec<Hit>> {
        let limit = f.limit.unwrap_or(30).clamp(1, 200) as usize;
        self.matches(query, limit, &self.allowed_rows(f)?)
    }

    /// `search` within rows already looked up (`allowed_rows`).
    fn matches(
        &self,
        query: &str,
        limit: usize,
        allowed: &Option<HashSet<i64>>,
    ) -> rusqlite::Result<Vec<Hit>> {
        let Some(match_expr) = fts_query(query) else {
            return Ok(Vec::new());
        };
        // Nothing may answer (a work view before anything is work): the
        // window below would widen to every match looking for one.
        if allowed.as_ref().is_some_and(HashSet::is_empty) {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT rowid, -bm25(memories_fts) FROM memories_fts \
             WHERE memories_fts MATCH ?1 ORDER BY bm25(memories_fts) LIMIT ?2",
        )?;
        // Only the best matches are ranked, in a window that widens until
        // the filter has let `limit` of them through or there are no more.
        // Sorting every match of a common word was half a slow search. A
        // narrow view (a work session's) lets through a small share of the
        // matches, so its window starts at what that share needs: one
        // ranking rather than three, each as costly as the last.
        let mut window = match &allowed {
            Some(a) => {
                let rows: Option<i64> =
                    self.conn
                        .query_row("SELECT max(rowid) FROM memories", [], |r| r.get(0))?;
                (limit * 16).max(limit * 2 * rows.unwrap_or(0) as usize / a.len())
            }
            _ => limit * 16,
        };
        let ranked = loop {
            let mut ranked: Vec<(i64, f64)> = Vec::with_capacity(limit);
            let mut seen = 0;
            let mut rows = stmt.query(params![match_expr, window as i64])?;
            while let Some(r) = rows.next()? {
                seen += 1;
                let rowid: i64 = r.get(0)?;
                if allowed.as_ref().is_none_or(|a| a.contains(&rowid)) {
                    ranked.push((rowid, r.get(1)?));
                    if ranked.len() == limit {
                        break;
                    }
                }
            }
            if ranked.len() == limit || seen < window {
                break ranked;
            }
            window *= 8;
        };
        let mut get = self
            .conn
            .prepare_cached(&format!("SELECT {COLS} FROM memories WHERE rowid = ?1"))?;
        let mut out = Vec::with_capacity(ranked.len());
        for (rowid, score) in ranked {
            if let Some(memory) = get.query_row([rowid], Memory::from_row).optional()? {
                out.push(Hit { memory, score });
            }
        }
        Ok(out)
    }

    /// The rows a filtered recall may return, or `None` for all of them:
    /// looked up once through the index rather than joining every match to
    /// its row to ask. A common word matches most of the store, and that
    /// join cost 8 ms of a 9 ms search on 50,000 memories.
    /// Unlike `list`, recall with a project also returns global memories:
    /// "prefers pnpm" has no project but still applies while working inside one.
    fn allowed_rows(&self, f: &ListFilter) -> rusqlite::Result<Option<HashSet<i64>>> {
        if f.view.sees_everything() && f.kind.is_none() {
            return Ok(None);
        }
        let (sql, args) = allowed_sql(f);
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(args.iter()), |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>().map(Some)
    }

    /// How many memories should be searchable, and how many actually are.
    ///
    /// The index mirrors the active rows and is maintained by hand at one
    /// choke point rather than by triggers. That is the right trade for a
    /// mirror that has to follow supersede, but it means a bug anywhere near
    /// that point shows up as memories quietly not being found — which to the
    /// person using it is indistinguishable from having lost them.
    pub fn fts_drift(&self) -> rusqlite::Result<(i64, i64)> {
        let active = self.conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE status = 'active'",
            [],
            |r| r.get(0),
        )?;
        // Not `COUNT(*) FROM memories_fts`: for an external-content table that
        // reads the content table and would report agreement no matter how
        // broken the index is. fts_vocab asks the index itself.
        //
        // A memory whose text tokenises to nothing would not appear here and
        // would read as drift. Rebuilding is cheap and idempotent, so the cost
        // of that is a redundant repair rather than a wrong answer.
        let indexed =
            self.conn
                .query_row("SELECT COUNT(DISTINCT doc) FROM fts_vocab", [], |r| {
                    r.get(0)
                })?;
        Ok((active, indexed))
    }

    /// Throw the index away and build it again from the active rows.
    pub fn fts_repair(&mut self) -> rusqlite::Result<i64> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO memories_fts(memories_fts) VALUES ('delete-all')",
            [],
        )?;
        let rows: Vec<(i64, String, Option<String>)> = {
            let mut stmt =
                tx.prepare("SELECT rowid, content, subject FROM memories WHERE status = 'active'")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        let n = rows.len() as i64;
        for (rowid, content, subject) in rows {
            fts_add(&tx, rowid, &content, subject.as_deref())?;
        }
        tx.commit()?;
        Ok(n)
    }

    /// The keyword half of a search (`fuse`), deeper than the page so the
    /// fusion has something to weigh. Separate so a caller can run it while
    /// the query is still being embedded.
    pub fn keyword_side(&self, query: &str, f: &ListFilter) -> rusqlite::Result<Words> {
        let limit = f.limit.unwrap_or(30).clamp(1, 200);
        let wide = limit as usize * 3;
        let allowed = self.allowed_rows(f)?;
        // Of a question in another language only what is written the same in
        // every language is looked for by word: an id, a commit.
        let foreign = match self.reads(query)? {
            true => None,
            false => {
                let ids: String = words(query)
                    .filter(|w| is_id(w))
                    .flat_map(|w| [w, " "])
                    .collect();
                Some(self.matches(&ids, wide, &allowed)?)
            }
        };
        Ok(Words {
            hits: self.matches(query, wide, &allowed)?,
            named: self.named(query, &allowed)?,
            foreign,
        })
    }

    /// The memories holding an id or a commit the question names, in the
    /// order it names them. An id held by more than `NAMES_AT_MOST` of the
    /// rows a reader may see ("utf8", "e5") is a common word and names
    /// nothing; only the first `NAMED_IDS` different ids are looked up.
    /// Known limit: a name that is no id ("d3" the library, "bm25") reads as
    /// one when few memories hold it, and brings them.
    fn named(&self, query: &str, allowed: &Option<HashSet<i64>>) -> rusqlite::Result<Vec<Hit>> {
        let mut asked = HashSet::new();
        let mut out: Vec<Hit> = Vec::new();
        for id in words(query).filter(|w| is_id(w)) {
            if asked.len() == NAMED_IDS {
                break;
            }
            if !asked.insert(id.to_lowercase()) {
                continue;
            }
            let held = self.matches(id, NAMES_AT_MOST + 1, allowed)?;
            if held.len() <= NAMES_AT_MOST {
                for hit in held {
                    if !out.iter().any(|h| h.memory.id == hit.memory.id) {
                        out.push(hit);
                    }
                }
            }
        }
        Ok(out)
    }

    /// Whether the store holds at least half the words of `query`, the
    /// commonest ones included. A question in a language the memories are
    /// not written in fails, whichever language that is, and so does one
    /// made of names nothing was saved under.
    ///
    /// Known limit: below `KNOWS_A_LANGUAGE` memories every question reads,
    /// so one in another language needs both halves to agree, as before.
    /// Known limit: the words are looked for in every active memory, whatever
    /// its project or label and held back or not, so a few memories in the
    /// question's language that its reader is not shown can still make it read.
    fn reads(&self, query: &str) -> rusqlite::Result<bool> {
        let few: bool = self.conn.query_row(
            "SELECT count(*) < ?1 FROM \
             (SELECT 1 FROM memories WHERE status = 'active' LIMIT ?1)",
            [KNOWS_A_LANGUAGE],
            |r| r.get(0),
        )?;
        if few {
            return Ok(true);
        }
        let mut held = self
            .conn
            .prepare_cached("SELECT 1 FROM memories_fts WHERE memories_fts MATCH ?1 LIMIT 1")?;
        // A number, an id or a hash is a word of no language, and a pasted
        // log says its few words over and over: either would make a message
        // in the store's own language read as another.
        let mut asked = std::collections::HashSet::new();
        let mut seen = 0;
        for word in words(query).filter(|w| !numbered(w)) {
            if asked.len() == READ_WORDS {
                break;
            }
            if asked.insert(word.to_lowercase()) {
                seen += usize::from(held.exists([quoted(word)])?);
            }
        }
        Ok(seen * 2 >= asked.len())
    }

    /// The meaning half: the nearest vectors, as deep as `keyword_side`.
    /// `None` without a vector, so the fusion degrades to keywords alone.
    pub fn meaning_side(
        &self,
        vector: Option<(&[f32], f32)>,
        f: &ListFilter,
    ) -> rusqlite::Result<Option<Vec<(String, f32)>>> {
        let limit = f.limit.unwrap_or(30).clamp(1, 200) as usize;
        vector
            .map(|(v, floor)| self.nearest(v, floor, &f.view, limit * 3))
            .transpose()
    }

    /// Keyword and meaning, merged, given the two halves.
    ///
    /// Reciprocal rank fusion rather than a weighted sum of scores: bm25 and
    /// cosine are not on the same scale and never will be, so blending the
    /// numbers means inventing a conversion rate between them. Blending the
    /// *positions* needs no such invention — a result both methods rank highly
    /// wins, and one that only keyword search can find still places.
    ///
    /// With no vectors this degrades to exactly the keyword search it replaced.
    ///
    /// A question the store cannot read by word (`Words::named`) is ranked
    /// by meaning, counted for both halves: its plain words find only what
    /// shares a name with it by accident, so requiring their vote would hide
    /// every memory written in another language. An id it names is no
    /// accident and still votes.
    /// Known limit: a memory with no vector yet is then found only by an id.
    ///
    /// A memory holding a rare id the question names (`Words::named`) comes
    /// first, at a score both rankers' agreement would give
    /// (`hook::both_agree`), vectors or not and in any language: an id means
    /// nothing to an embedder, so agreement never found it.
    /// Measured on 60
    /// notes of one store asked for in six languages: in the one the rule was
    /// chosen on, the right note pushed for 31 wordings before and 50 after
    /// (bench/README.md, "A question in another language").
    pub fn fuse(
        &self,
        keyword: Words,
        semantic: Option<Vec<(String, f32)>>,
        f: &ListFilter,
    ) -> rusqlite::Result<Vec<Hit>> {
        let limit = f.limit.unwrap_or(30).clamp(1, 200) as usize;
        let Words {
            hits: keyword,
            named,
            foreign,
        } = keyword;
        let first = |ranked: &mut Vec<(String, f64)>| {
            ranked.retain(|(id, _)| !named.iter().any(|h| h.memory.id == *id));
            let ahead = named
                .iter()
                .enumerate()
                .map(|(place, h)| (h.memory.id.clone(), named_score(place)));
            ranked.splice(0..0, ahead);
            ranked.truncate(limit);
        };
        let Some(semantic) = semantic else {
            let mut ranked = keyword
                .iter()
                .map(|h| (h.memory.id.clone(), h.score))
                .collect();
            first(&mut ranked);
            return self.hits(ranked, keyword.into_iter().chain(named));
        };
        let (foreign, keyword) = (foreign.is_some(), foreign.unwrap_or(keyword));

        let by_meaning: Vec<String> = semantic.into_iter().map(|(id, _)| id).collect();
        let by_word = match foreign {
            true => by_meaning.clone(),
            false => keyword.iter().map(|h| h.memory.id.clone()).collect(),
        };
        let mut ranked = by_rank(by_word, by_meaning);
        if foreign {
            // An id or a commit the question names votes for the memory that
            // holds it. One meaning did not find keeps the last places of the
            // page for a recall, at the score of one ranking: under anything
            // pushed unasked (`hook::both_agree`).
            for (place, hit) in keyword.iter().enumerate() {
                if let Some((_, score)) = ranked.iter_mut().find(|(id, _)| *id == hit.memory.id) {
                    *score += 1.0 / (61.0 + place as f64);
                }
            }
            ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            ranked.truncate(limit);
            let lone: Vec<String> = keyword
                .iter()
                .map(|h| &h.memory.id)
                .filter(|id| !ranked.iter().any(|(had, _)| had == *id))
                .take(limit / WORD_PLACES)
                .cloned()
                .collect();
            ranked.truncate(limit - lone.len().min(limit));
            ranked.extend(by_rank(lone, None));
        }
        first(&mut ranked);
        self.hits(ranked, keyword.into_iter().chain(named))
    }

    /// The ranked ids as hits. Rows the keyword pass already read are reused;
    /// only what meaning added is fetched.
    fn hits(
        &self,
        ranked: Vec<(String, f64)>,
        read: impl IntoIterator<Item = Hit>,
    ) -> rusqlite::Result<Vec<Hit>> {
        let mut known: std::collections::HashMap<String, Memory> = read
            .into_iter()
            .map(|h| (h.memory.id.clone(), h.memory))
            .collect();
        let mut out = Vec::with_capacity(ranked.len());
        for (id, score) in ranked {
            let memory = match known.remove(&id) {
                Some(memory) => Some(memory),
                None => self.get(&id)?,
            };
            if let Some(memory) = memory {
                out.push(Hit { memory, score });
            }
        }
        Ok(out)
    }

    /// How much of the store is searchable by meaning.
    pub fn embedding_coverage(&self) -> rusqlite::Result<(i64, i64)> {
        let total = self.conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE status='active'",
            [],
            |r| r.get(0),
        )?;
        let embedded = self.conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE status='active' AND embedding IS NOT NULL",
            [],
            |r| r.get(0),
        )?;
        Ok((embedded, total))
    }

    /// Memories with no vector yet, oldest first so a backlog drains in the
    /// order it arrived.
    pub fn unembedded(&self, limit: i64) -> rusqlite::Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare(
            // Content alone. The subject used to be prepended as context, and
            // measured with e5 it costs five points of "right note in the top
            // thirty": a topic word in front of every note makes notes on
            // one topic look alike to the model.
            "SELECT id, content FROM memories \
             WHERE embedding IS NULL AND status != 'forgotten' ORDER BY created_at LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect()
    }

    pub fn set_embedding(&self, id: &str, vector: &[f32]) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE memories SET embedding = ?2, embedded = 1 WHERE id = ?1",
            params![id, encode_vector(vector)],
        )?;
        Ok(())
    }

    /// Drop every vector, for when the embedding model changes and the old
    /// ones stop being comparable to the new ones.
    pub fn clear_embeddings(&self) -> rusqlite::Result<usize> {
        // A typed sentence is kept only to be compared by its vector, so it
        // goes with it rather than being compared across two models.
        self.conn.execute("DELETE FROM user_sentences", [])?;
        crate::archive::clear_embeddings(self)?;
        self.conn
            .execute("UPDATE memories SET embedding = NULL, embedded = 0", [])
    }

    /// Nearest active memories by cosine similarity.
    ///
    /// A full scan, on purpose. Vectors are unit-length so similarity is a dot
    /// product, and at 384 dimensions a 50,000-memory store is 77 MB to read
    /// and a few million multiply-adds. Measured at 37 ms over 20,000
    /// memories, against a 50 ms budget for a whole recall — cheaper than
    /// carrying a vector index, which means a dependency and a second
    /// structure to keep consistent with the rows.
    ///
    /// Known limit: revisit at ~100k memories, where the scan stops being free.
    /// The answer then is probably `turbovec` (Rust, MIT, TurboQuant
    /// quantisation, brute force over compressed vectors) rather than
    /// sqlite-vec: it is a plain crate instead of a C extension, so it
    /// cross-compiles to every release target without a C toolchain, and 2-bit
    /// compression puts 100k vectors in ~10 MB where f32 needs ~154 MB — the
    /// difference between fitting the idle budget and abandoning it.
    ///
    /// Two things to measure before believing any of that. Its published
    /// gains are at 1536 dimensions and its own README says 2-bit accuracy
    /// varies with dimensionality, so it wants checking at our 384. And it
    /// holds its index resident, where this holds nothing between queries —
    /// that is a change of storage architecture, not a change of dependency.
    pub fn nearest(
        &self,
        query: &[f32],
        floor: f32,
        view: &View,
        limit: usize,
    ) -> rusqlite::Result<Vec<(String, f32)>> {
        let (sql, args) = nearest_sql(view);
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(args.iter()))?;

        // Nearest is not the same as related. Without a floor this always
        // returns something — ask about a topic the store knows nothing about
        // and it hands back the least-unrelated rows it has, which then place
        // in the fused ranking and read as answers. Keyword search has no such
        // failure mode: no match means no result, and vectors have to be held
        // to the same standard.
        let floor = floor_override().unwrap_or(floor);
        // Scored straight from the row's bytes: copying each vector out first
        // was a fifth of the scan.
        let mut scored: Vec<(String, f32)> = Vec::new();
        while let Some(row) = rows.next()? {
            let Ok(blob) = row.get_ref(1)?.as_blob() else {
                continue;
            };
            let score = dot_bytes(query, blob);
            if score >= floor {
                scored.push((row.get(0)?, score));
            }
        }
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(limit);
        Ok(scored)
    }
}

/// The rows a keyword recall with this filter may return.
fn allowed_sql(f: &ListFilter) -> (String, Vec<Value>) {
    let mut base = String::from("status = 'active'");
    let mut args: Vec<Value> = Vec::new();
    if let Some(k) = &f.kind {
        base.push_str(" AND type = ?");
        args.push(Value::Text(k.clone()));
    }
    f.view.select("rowid", &base, &args)
}

/// The rows a vector search compares against.
fn nearest_sql(view: &View) -> (String, Vec<Value>) {
    view.select(
        "id, embedding",
        "status='active' AND embedding IS NOT NULL",
        &[],
    )
}

pub(super) fn fts_add(
    tx: &Connection,
    rowid: i64,
    content: &str,
    subject: Option<&str>,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO memories_fts(rowid, content, subject) VALUES (?1, ?2, ?3)",
        params![rowid, content, subject],
    )?;
    // Searchable by keyword now, so by meaning as soon as it can be. Woken
    // before the commit, which is safe only because the daemon holds one
    // connection: the woken pass waits for this one's lock.
    crate::embed::wake();
    Ok(())
}

pub(super) fn fts_remove(
    tx: &Connection,
    rowid: i64,
    content: &str,
    subject: Option<&str>,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO memories_fts(memories_fts, rowid, content, subject) VALUES ('delete', ?1, ?2, ?3)",
        params![rowid, content, subject],
    )?;
    Ok(())
}

/// User text → a safe FTS5 MATCH expression. Every term is quoted so that
/// FTS5 operators in user input are data, not syntax. OR-joined: bm25 already
/// ranks documents matching more terms higher, and AND returns empty too often
/// for natural-language queries.
/// Words carried by nearly every sentence, which therefore say nothing about
/// which sentence is wanted.
///
/// English only, like the extraction prompt. A stemmer or a stopword-aware
/// tokeniser would be the general answer; this is the version that fits in a
/// constant and fixes the failure that matters.
const STOPWORDS: &[&str] = &[
    "a", "about", "all", "am", "an", "and", "any", "are", "as", "at", "be", "been", "but", "by",
    "can", "did", "do", "does", "for", "from", "get", "had", "has", "have", "how", "i", "if", "in",
    "is", "it", "its", "me", "my", "no", "not", "of", "on", "or", "our", "out", "so", "some",
    "than", "that", "the", "their", "them", "then", "there", "these", "they", "this", "to", "up",
    "us", "was", "we", "were", "what", "when", "where", "which", "who", "why", "will", "with",
    "would", "you", "your",
];

/// Turn a question into an FTS match expression.
///
/// Stopwords are dropped, and that is not tidiness. Joining every token with
/// OR meant "what is the airspeed of a swallow" matched most of the store
/// through "the" and "is" — so a question about something never discussed came
/// back with five confident-looking answers, and "nothing is known about that"
/// was an answer the search could not give. Ranking did not save it: bm25
/// orders the results, it does not decide whether there should be any.
///
/// When nothing but stopwords remains the keyword channel returns nothing,
/// which is correct. Meaning is the vector channel's job.
fn fts_query(raw: &str) -> Option<String> {
    let terms = fts_terms(raw);
    (!terms.is_empty()).then(|| terms.join(" OR "))
}

/// How many memories a store needs before the words it holds tell its
/// language. Ten of one store's notes held under half the words of most
/// English questions put to it, fifty of 3%, a hundred of none
/// (bench/README.md, "A question in another language").
const KNOWS_A_LANGUAGE: i64 = 100;

/// The most memories an id may be held by and still name them
/// (`Store::named`), and how many different ids of a question are looked up.
const NAMES_AT_MOST: usize = 3;
const NAMED_IDS: usize = 8;

/// The most a memory no named id brought can score in `Store::fuse`: both
/// rankings' first place, and on a question in another language an id's own
/// vote on top. Every memory a named id brought scores above it.
const AGREED_AT_MOST: f64 = 3.0 / 61.0;

/// The score of the memory in this place among those the question's rare
/// ids hold (`Store::fuse`): above all the rest, and pushed (`hook::both_agree`).
pub(crate) fn named_score(place: usize) -> f64 {
    AGREED_AT_MOST + 1.0 / (61.0 + place as f64)
}

/// Did a rare id the question names bring this memory (`named_score`)? A
/// keyword-only score is in bm25 units, which `hook::both_agree` puts at 1
/// or more.
pub(crate) fn named_by_id(score: f64) -> bool {
    score > AGREED_AT_MOST + 1e-9 && score < 1.0
}

/// One place in this many of a page is kept for what only an id found,
/// when a question in another language is ranked by meaning (`Store::fuse`).
const WORD_PLACES: usize = 5;

/// How many different words of a question `Store::reads` looks up: its
/// language shows in the first of them, and a pasted page has thousands.
const READ_WORDS: usize = 64;

/// The words of a question worth looking for, each quoted for a match.
pub(crate) fn fts_terms(raw: &str) -> Vec<String> {
    words(raw)
        .filter(|t| !STOPWORDS.contains(&t.to_lowercase().as_str()))
        .map(quoted)
        .collect()
}

fn words(raw: &str) -> impl Iterator<Item = &str> {
    raw.split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '-')
        .filter(|t| t.chars().any(|c| c.is_alphanumeric()))
}

/// An id, a commit, a number: a word of no language (`Store::reads`).
fn numbered(word: &str) -> bool {
    word.chars().any(char::is_numeric)
}

/// An id, a commit: a word holding both a letter and a digit.
fn is_id(word: &str) -> bool {
    numbered(word) && word.chars().any(char::is_alphabetic)
}

/// One word as a match for itself and nothing else.
fn quoted(word: &str) -> String {
    format!("\"{}\"", word.replace('"', "\"\""))
}

/// Two rankings merged by position, best first (`Store::fuse`).
pub(crate) fn by_rank<T: Eq + std::hash::Hash>(
    a: impl IntoIterator<Item = T>,
    b: impl IntoIterator<Item = T>,
) -> Vec<(T, f64)> {
    const K: f64 = 60.0; // the usual damping: rank 1 is worth ~1.6× rank 10
    let mut fused: std::collections::HashMap<T, f64> = std::collections::HashMap::new();
    for (rank, id) in a.into_iter().enumerate().chain(b.into_iter().enumerate()) {
        *fused.entry(id).or_default() += 1.0 / (K + rank as f64 + 1.0);
    }
    let mut ranked: Vec<(T, f64)> = fused.into_iter().collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    ranked
}

/// A hand-set floor, for trying a different model without a rebuild.
///
/// The floor normally comes from the backend, because the two do not share a
/// scale. The local model's scores sit high and close together, so its floor
/// is 0.74; an API embedding spreads them further and takes 0.35. One global
/// constant would be wrong for whichever backend it was not chosen for. The
/// measurement behind the local figure, and why there is no clean gap to put
/// a floor in, is on `local_embed::FLOOR`.
pub(crate) fn floor_override() -> Option<f32> {
    std::env::var("DELIAS_EMBED_FLOOR").ok()?.parse().ok()
}

pub(super) fn encode_vector(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

pub(super) fn decode_vector(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|q| f32::from_le_bytes(*q))
        .collect()
}

/// Cosine similarity against a vector still in its stored bytes, given both
/// sides are stored unit-length.
pub(super) fn dot_bytes(a: &[f32], bytes: &[u8]) -> f32 {
    let (quads, _) = bytes.as_chunks::<4>();
    // A vector written by a different model has a different width; scoring it
    // against this query would compare unrelated numbers.
    if quads.len() != a.len() {
        return f32::MIN;
    }
    a.iter()
        .zip(quads)
        .map(|(x, q)| x * f32::from_le_bytes(*q))
        .sum()
}
