//! A session's mode: personal, work, or either of them without recording.
//!
//! The mode belongs to the session, never to a folder: the user chooses it
//! for the session they are in, and the next one starts personal again.
//! Here the types, their spelling, and which session a request comes from;
//! the store decides a session's mode (`Store::mode_of`), the mode it was in
//! at a moment (`Store::mode_at`), and switches it
//! (`Store::set_session_mode`). A memory keeps the mode of the stretch it was
//! said in: switching never relabels what was saved.

use crate::store::Store;

/// Which memories a session is shown and how what it saves is labelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Sees every memory; saves under the store's own label, as always.
    Personal,
    /// Sees only work memories and the pinned rules; saves `work:<name>`.
    Work,
}

impl Mode {
    /// The mode a memory's label puts it in: work for a `work:` label,
    /// personal for any other or none.
    pub fn of_label(scope: Option<&str>) -> Mode {
        match scope.is_some_and(|s| s.starts_with("work:")) {
            true => Mode::Work,
            false => Mode::Personal,
        }
    }
}

/// A session's mode as the store holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionMode {
    pub mode: Mode,
    /// Whether anything from the session is kept. `off` reads as before and
    /// keeps nothing.
    pub record: bool,
}

/// What the user chose: `/delias:<x>`, `delias <x>`, the `session_mode`
/// tool, `delias session <x>`, or `DELIAS_MODE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Personal,
    Work,
    Off,
}

/// Who is asking: the session, when the caller knows it, and the mode its
/// environment asks for (`DELIAS_MODE`, sent as `X-Delias-Mode`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Who {
    pub session: Option<String>,
    pub hint: Option<Choice>,
    /// With no `session`: the sessions the caller may be in, when its agent
    /// process named more than one and which cannot be told. It reads as the
    /// strictest of them, and writes work only if all of them are work
    /// (`Store::mode_of`, `Store::label_of`).
    pub among: Vec<String>,
}

/// Why a save from a caller in more than one possible session was refused
/// when one of them keeps nothing.
pub const AMONG_UNKEPT: &str = "not saved: this agent process has run more than one session, \
     one of them was discarded or keeps no record, and Delias cannot tell which one this call \
     comes from";

/// What a save from a caller in more than one possible session is told.
pub const UNSIGNED: &str = "Saved and tied to no session: this agent process has run more \
     than one session and Delias cannot tell which one this call comes from, so it is marked work \
     only if every one of them is a work session, and switching or discarding a session will not \
     reach it.";

/// Meta, per session: its mode, once one was chosen. `session_mode:<id>`.
pub const SESSION_MODE: &str = "session_mode:";
/// Meta, per session: every switch of its mode, one `<unix ms> <stored>` per
/// line, oldest first, the first line the mode before the first switch.
/// Written with `session_mode:`; read by `Store::mode_at`. `mode_log:<id>`.
pub const MODE_LOG: &str = "mode_log:";
/// Meta, per session: when the prompt hook last saw a message from the user,
/// in unix ms (`Store::note_prompt`). `last_prompt:<id>`.
pub const LAST_PROMPT: &str = "last_prompt:";
/// How long before its hook reached the daemon a prompt's line may be
/// stamped: a switch to off by the agent's tool is logged this far before
/// the last prompt. The line is stamped about when the hook starts; on this
/// machine's transcripts the hook's result followed it by a median 0.09 s.
/// Generous, since what it costs is the last seconds before a prompt.
pub const PROMPT_SLACK_MS: i64 = 5_000;
/// Told to the agent with the news of a switch to work from personal, once:
/// what it learned before the switch was said in a personal stretch and
/// stays there.
pub const NOT_INTO_WORK: &str = "What you learned earlier in this session, while it was \
     personal, stays personal: do not save it into work memory.";
/// Told to the agent with the news that the session records again, once:
/// what was said while it kept nothing is not to be saved now.
pub const NOT_FROM_OFF: &str = "Nothing said while this session was not recording is kept: \
     do not save any of it now.";
/// Meta, per session: the user switched its mode and its agent has not been
/// told yet, holding the modes it was in before each such switch, comma
/// separated (`SessionMode::stored`). Taken by the prompt hook's next
/// search. `mode_news:<id>`.
pub const MODE_NEWS: &str = "mode_news:";
/// Meta: when a mode was first chosen in this store.
pub const MODES_USED: &str = "modes_used";
/// The headers that carry `Who` to the daemon.
pub const SESSION_HEADER: &str = "x-delias-session";
pub const MODE_HEADER: &str = "x-delias-mode";
/// The agent process a caller runs under (`watcher::agent_process`), sent by
/// the hooks and by a shim that names no session: Codex's.
pub const PROCESS_HEADER: &str = "x-delias-process";

/// Sent by the hooks beside the process, and by nothing else: the session a
/// hook names is noted as one its process runs. A shim that can sign sends
/// its session and process too, and is not noted.
pub const HOOK_HEADER: &str = "x-delias-hook";

/// Meta, per agent process (`<pid>:<started at>`): the sessions its hooks
/// named, space-separated in the order first named. In the store, not in
/// memory, so a daemon restarted under a running agent (as `install` does)
/// still knows them.
pub const NAMED_BY: &str = "named_by:";
/// How many sessions are kept per process: enough for a desktop app's day,
/// little enough for one row.
const NAMED_KEPT: usize = 64;

/// Note that `process`'s hooks named `session`. Once a process has named
/// two, its shim cannot tell which of them a call comes from: not even in
/// Codex's terminal app, where the thread last named is not always the one
/// calling, since its agent can start background threads that run, and fire
/// hooks, beside it (seen live, Codex 0.172). A process noted for the first
/// time is when rows of processes that have exited are dropped, so the rows
/// follow what is running, as `watcher::note_mcp_connected` does for its
/// marks.
fn note(store: &Store, process: &str, session: &str) -> rusqlite::Result<()> {
    // Kept space-separated: an id with a space in it would read back as two.
    if session.contains(char::is_whitespace) {
        return Ok(());
    }
    let key = format!("{NAMED_BY}{process}");
    let had = store.meta_get(&key)?;
    let mut named: Vec<&str> = had
        .as_deref()
        .map_or(Vec::new(), |v| v.split(' ').collect());
    if named.contains(&session) {
        return Ok(());
    }
    named.push(session);
    let from = named.len().saturating_sub(NAMED_KEPT);
    store.meta_set(&key, &named[from..].join(" "))?;
    if had.is_none() {
        for k in store.meta_keys(NAMED_BY)? {
            if k != key && !crate::watcher::is_running(&k[NAMED_BY.len()..]) {
                store.meta_delete(&k)?;
            }
        }
    }
    Ok(())
}

/// The sessions `process`'s hooks named, oldest first.
fn named_by(store: &Store, process: &str) -> rusqlite::Result<Vec<String>> {
    Ok(store
        .meta_get(&format!("{NAMED_BY}{process}"))?
        .map(|v| v.split(' ').map(str::to_string).collect())
        .unwrap_or_default())
}

impl SessionMode {
    /// A session nobody chose a mode for: what every session was before.
    pub const DEFAULT: SessionMode = SessionMode {
        mode: Mode::Personal,
        record: true,
    };

    /// What a session in this mode becomes when the user chooses `choice`:
    /// `off` keeps what it sees and stops recording; the other two set what
    /// it sees and record again.
    pub fn after(self, choice: Choice) -> SessionMode {
        match choice {
            Choice::Personal => SessionMode::DEFAULT,
            Choice::Work => SessionMode {
                mode: Mode::Work,
                record: true,
            },
            Choice::Off => SessionMode {
                record: false,
                ..self
            },
        }
    }

    /// As `session_mode:<id>` holds it.
    pub fn stored(self) -> &'static str {
        match (self.mode, self.record) {
            (Mode::Personal, true) => "personal",
            (Mode::Work, true) => "work",
            (Mode::Personal, false) => "personal off",
            (Mode::Work, false) => "work off",
        }
    }

    pub fn from_stored(value: &str) -> Option<SessionMode> {
        [Choice::Personal, Choice::Work]
            .into_iter()
            .flat_map(|c| {
                [
                    Self::DEFAULT.after(c),
                    Self::DEFAULT.after(c).after(Choice::Off),
                ]
            })
            .find(|m| m.stored() == value)
    }

    /// What the agent is told about the mode: at a session's start, unless it
    /// is personal and recording as every session was before modes; and once
    /// after the user switches it.
    pub fn agent_line(self) -> &'static str {
        match (self.mode, self.record) {
            (_, false) => {
                "Delias: nothing from this session is recorded. Memory is read as usual; \
                 do not call remember."
            }
            (Mode::Work, true) => {
                "Delias: this is a work session. The user's personal memories are not shown \
                 here, and what you save is marked work."
            }
            (Mode::Personal, true) => {
                "Delias: this is a personal session. Every memory can be shown here, and \
                 what you save is personal."
            }
        }
    }

    /// What the agent is told, once, after the session was switched to this
    /// mode from those in `passed`, the modes it was in since its agent last
    /// heard: `agent_line` and `cautions`.
    pub fn news_line(self, passed: &[SessionMode]) -> String {
        std::iter::once(self.agent_line())
            .chain(self.cautions(passed))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// What the agent must leave unsaved on reaching this mode from those in
    /// `passed`: in work, what it learned while the session was personal;
    /// once recording again, what was said while it was not.
    pub fn cautions(self, passed: &[SessionMode]) -> Vec<&'static str> {
        let mut said = Vec::new();
        if self.record && self.mode == Mode::Work && passed.iter().any(|m| m.mode == Mode::Personal)
        {
            said.push(NOT_INTO_WORK);
        }
        if self.record && passed.iter().any(|m| !m.record) {
            said.push(NOT_FROM_OFF);
        }
        said
    }

    /// `personal`, `work` or `off`: the mode in one word, as the indicator
    /// shows it.
    pub fn word(self) -> &'static str {
        match (self.mode, self.record) {
            (_, false) => "off",
            (Mode::Personal, true) => "personal",
            (Mode::Work, true) => "work",
        }
    }

    /// The line that tells the user which mode the session is in.
    pub fn line(self) -> &'static str {
        match (self.mode, self.record) {
            (_, false) => "Delias: no-record session (reads memory, keeps nothing)",
            (Mode::Personal, true) => "Delias: personal session",
            (Mode::Work, true) => "Delias: work session",
        }
    }
}

impl Choice {
    /// `personal`, `work` or `off`, in any case and with spaces around.
    pub fn parse(word: &str) -> Option<Choice> {
        match word.trim().to_ascii_lowercase().as_str() {
            "personal" => Some(Choice::Personal),
            "work" => Some(Choice::Work),
            "off" => Some(Choice::Off),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Choice::Personal => "personal",
            Choice::Work => "work",
            Choice::Off => "off",
        }
    }

    /// `DELIAS_MODE`, when it names a mode.
    pub fn from_env() -> Option<Choice> {
        crate::config::var("DELIAS_MODE")
            .ok()
            .as_deref()
            .and_then(Choice::parse)
    }
}

/// The mode a whole message chooses: `/delias:work` (Claude Code's command)
/// or `delias work` (said in Codex), in any case, with spaces at either end.
/// A message that only mentions them, "delias work is broken", chooses none.
pub fn chosen_in(message: &str) -> Option<Choice> {
    let message = message.to_ascii_lowercase();
    match message.split_whitespace().collect::<Vec<_>>().as_slice() {
        [command] => command.strip_prefix("/delias:").and_then(Choice::parse),
        ["delias", word] => Choice::parse(word),
        _ => None,
    }
}

impl Who {
    /// From a request's headers; `session` named in the request itself wins
    /// over the header. A hook names its session and its agent process, and
    /// that is noted; a caller naming only the process (Codex's shim) acts
    /// for the session that process's hooks named, if only one, and is among
    /// them all if more.
    pub fn from_headers(
        headers: &axum::http::HeaderMap,
        session: Option<String>,
        store: &Store,
    ) -> rusqlite::Result<Who> {
        let header = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|v| !v.is_empty())
        };
        let session = session.or_else(|| header(SESSION_HEADER).map(str::to_string));
        let (session, among) = match (session, header(PROCESS_HEADER)) {
            (Some(s), Some(p)) => {
                if header(HOOK_HEADER).is_some() {
                    note(store, p, &s)?;
                }
                (Some(s), Vec::new())
            }
            (None, Some(p)) => match named_by(store, p)? {
                mut one if one.len() == 1 => (one.pop(), Vec::new()),
                many => (None, many),
            },
            (s, None) => (s, Vec::new()),
        };
        Ok(Who {
            session,
            hint: header(MODE_HEADER).and_then(Choice::parse),
            among,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The agent is told to leave the personal stretch out of work only when
    /// there was one since it last heard, and to leave a no-record stretch
    /// unsaved whenever the session records again after one.
    #[test]
    fn the_news_of_a_switch_names_only_the_stretches_it_passed() {
        let work = SessionMode::DEFAULT.after(Choice::Work);
        let personal = SessionMode::DEFAULT;
        let off = |m: SessionMode| m.after(Choice::Off);
        assert_eq!(work.cautions(&[personal]), vec![NOT_INTO_WORK]);
        assert_eq!(work.cautions(&[work, off(work)]), vec![NOT_FROM_OFF]);
        assert_eq!(
            work.cautions(&[personal, off(personal)]),
            vec![NOT_INTO_WORK, NOT_FROM_OFF]
        );
        assert_eq!(personal.cautions(&[off(personal)]), vec![NOT_FROM_OFF]);
        assert_eq!(personal.cautions(&[work]), Vec::<&str>::new());
        assert_eq!(off(work).cautions(&[personal]), Vec::<&str>::new());
        assert_eq!(
            work.news_line(&[personal]),
            format!("{} {NOT_INTO_WORK}", work.agent_line())
        );
    }

    #[test]
    fn every_mode_reads_back_as_it_was_stored() {
        let all = [Choice::Personal, Choice::Work].map(|c| SessionMode::DEFAULT.after(c));
        for m in all.into_iter().chain(all.map(|m| m.after(Choice::Off))) {
            assert_eq!(SessionMode::from_stored(m.stored()), Some(m));
        }
        assert_eq!(SessionMode::from_stored("off"), None);
    }

    #[test]
    fn off_keeps_what_the_session_sees_and_the_others_record_again() {
        let work_off = SessionMode::DEFAULT.after(Choice::Work).after(Choice::Off);
        assert_eq!((work_off.mode, work_off.record), (Mode::Work, false));
        assert_eq!(
            work_off.after(Choice::Personal),
            SessionMode::DEFAULT,
            "personal records again"
        );
        assert_eq!(SessionMode::DEFAULT.after(Choice::Off).mode, Mode::Personal);
    }

    #[test]
    fn who_is_read_from_the_headers_and_the_request_names_its_own_session() {
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let mut h = axum::http::HeaderMap::new();
        h.insert(SESSION_HEADER, "s-header".parse().unwrap());
        h.insert(MODE_HEADER, "Work".parse().unwrap());
        let who = Who::from_headers(&h, None, &store).unwrap();
        assert_eq!(who.session.as_deref(), Some("s-header"));
        assert_eq!(who.hint, Some(Choice::Work));
        assert_eq!(
            Who::from_headers(&h, Some("s-body".into()), &store)
                .unwrap()
                .session
                .as_deref(),
            Some("s-body")
        );
        h.insert(MODE_HEADER, "weekend".parse().unwrap());
        assert_eq!(Who::from_headers(&h, None, &store).unwrap().hint, None);
    }

    #[test]
    fn only_a_whole_message_chooses_a_mode() {
        assert_eq!(chosen_in("/delias:work"), Some(Choice::Work));
        assert_eq!(chosen_in("  /Delias:OFF \n"), Some(Choice::Off));
        assert_eq!(chosen_in("delias personal"), Some(Choice::Personal));
        assert_eq!(chosen_in(" DELIAS  work "), Some(Choice::Work));
        assert_eq!(chosen_in("delias work is broken"), None);
        assert_eq!(chosen_in("please run /delias:work"), None);
        assert_eq!(chosen_in("/delias:weekend"), None);
        assert_eq!(chosen_in("delias"), None);
        assert_eq!(chosen_in("work"), None);
    }

    #[test]
    fn a_choice_is_one_of_three_words() {
        assert_eq!(Choice::parse(" Work "), Some(Choice::Work));
        assert_eq!(Choice::parse("OFF"), Some(Choice::Off));
        assert_eq!(Choice::parse("private"), None);
        assert_eq!(Choice::parse(""), None);
    }

    /// Asked as the hooks and the shim ask: the hooks name their session and
    /// their process; the shim names only its process. Returns the shim's (session, among).
    fn ask(store: &Store, pairs: &[(&'static str, &str)]) -> (Option<String>, Vec<String>) {
        let mut h = axum::http::HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, v.parse().unwrap());
        }
        let who = Who::from_headers(&h, None, store).unwrap();
        (who.session, who.among)
    }

    #[test]
    fn a_shim_acts_for_the_one_session_its_process_s_hooks_named() {
        let dir = crate::store::scratch("delias-named-by");
        let store = Store::open(&dir.join("t.db")).unwrap();
        let p = crate::watcher::agent_process().unwrap();
        let p = p.as_str();
        let hook = |s: &Store, session: &str| {
            ask(
                s,
                &[
                    (PROCESS_HEADER, p),
                    (SESSION_HEADER, session),
                    (HOOK_HEADER, "1"),
                ],
            )
        };
        let shim = |s: &Store| ask(s, &[(PROCESS_HEADER, p)]);
        assert_eq!(shim(&store), (None, vec![]), "nothing named yet");
        // A shim that can sign sends its session too, and is not noted.
        ask(&store, &[(PROCESS_HEADER, p), (SESSION_HEADER, "signed")]);
        assert_eq!(shim(&store), (None, vec![]), "a shim names nothing");
        assert_eq!(hook(&store, "s1").0.as_deref(), Some("s1"));
        assert_eq!(shim(&store), (Some("s1".into()), vec![]));
        hook(&store, "s1");
        assert_eq!(shim(&store), (Some("s1".into()), vec![]));
        // Opened again, as a restarted daemon would.
        let store = Store::open(&dir.join("t.db")).unwrap();
        assert_eq!(
            shim(&store),
            (Some("s1".into()), vec![]),
            "kept across a restart"
        );
        hook(&store, "s2");
        let both = vec!["s1".to_string(), "s2".to_string()];
        assert_eq!(shim(&store), (None, both.clone()), "two sessions: no guess");
        hook(&store, "s1");
        assert_eq!(shim(&store), (None, both), "and it stays so");
        assert_eq!(
            ask(
                &store,
                &[(PROCESS_HEADER, "4243:other"), (SESSION_HEADER, "s9")]
            )
            .0
            .as_deref(),
            Some("s9"),
            "a session named outright wins"
        );
    }

    /// The rows follow the processes that are running: a process noted for
    /// the first time drops the rows of those that have exited, and only
    /// those.
    #[test]
    fn a_process_that_exited_is_forgotten_and_one_still_running_is_not() {
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let running = crate::watcher::agent_process().unwrap();
        let gone = "999999:Thu Jan 1 00:00:00 1970";
        for (p, s) in [
            (running.as_str(), "a"),
            (gone, "b"),
            ("1:not this start", "c"),
        ] {
            ask(
                &store,
                &[(PROCESS_HEADER, p), (SESSION_HEADER, s), (HOOK_HEADER, "1")],
            );
        }
        let rows = store.meta_keys(NAMED_BY).unwrap();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows.contains(&format!("{NAMED_BY}{running}")), "{rows:?}");
        assert!(!rows.contains(&format!("{NAMED_BY}{gone}")), "{rows:?}");
    }

    #[test]
    fn a_process_keeps_its_latest_sessions() {
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        for n in 0..NAMED_KEPT + 3 {
            note(&store, "7:x", &format!("s{n}")).unwrap();
        }
        let named = named_by(&store, "7:x").unwrap();
        assert_eq!(named.len(), NAMED_KEPT);
        assert_eq!(named[0], "s3");
        note(&store, "7:x", "two words").unwrap();
        assert_eq!(
            named_by(&store, "7:x").unwrap(),
            named,
            "not read back as two"
        );
    }
}
