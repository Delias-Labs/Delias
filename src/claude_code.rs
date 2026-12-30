//! Extraction through the Claude Code already on this machine: one
//! `claude -p` process per question, signed in the way its user signed it
//! in. Delias never sees the login, and only `install` and `setup` choose
//! this (`cli::settle_compute`), never the daemon.
//!
//! What every question shares is in `STATE`: whether Claude Code may be asked
//! at all right now. A plan near its limit, a login that has gone and a
//! version too old all end the same way: nothing is started, the queue waits
//! as it is, and `held` says why.
//!
//! `claude -p` acts on parts of what it is given: `outgoing` and `command`
//! are what keep a conversation from being one.

use crate::config::Config;
use crate::llm::{self, Extracted, Extractor};
use crate::os::Group;
use crate::store::now;
use anyhow::{Context, Result};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// With the wording extraction has now it keeps what matters as often as
/// Sonnet, at about a tenth of the price.
pub const DEFAULT_MODEL: &str = "haiku";

/// The share of a plan's limit past which the rest is left to its owner.
const STOP_AT: f64 = 0.80;

/// How often, in seconds, who is signed in is looked at again.
const RECHECK: i64 = 300;

/// How long, in seconds, a login that looked like a plan and behaved like
/// something else is left alone: looking at it again would say "a plan" again,
/// and cost another call to find out.
const DISTRUST: i64 = 24 * 3600;

/// How long Claude Code may take to say who is signed in.
pub const LOGIN_DEADLINE: Duration = Duration::from_secs(5);

/// The plans whose calls count against limits Claude Code reports. Any other
/// (an enterprise seat can be billed by use) is for its user to say yes to.
const PLANS: [&str; 4] = ["pro", "max", "ultra", "team"];

/// Failures of the account, or of what was asked for with it: every job would
/// fail the same way.
const REFUSALS: [&str; 6] = [
    "oauth_org_not_allowed",
    "account_on_hold",
    "billing_error",
    "model_not_found",
    "cloud_credential_error",
    "verification_required",
];

/// Why Claude Code is not asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    PlanLimit,
    SignedOut,
    /// Signed in with something that may be billed per call, which nobody
    /// agreed to.
    Billed,
    /// It answered without saying how much of the plan is used, and nobody
    /// agreed to that either.
    NoLimits,
    /// The account or the model was turned down.
    Refused,
    /// It does not know a flag, or its answer about the login is unreadable.
    Outdated,
    /// It did not say who is signed in within `LOGIN_DEADLINE`.
    Slow,
    Missing,
    /// `DELIAS_CLAUDE` names a file by a path that depends on where it is
    /// read from.
    NotAFullPath,
}

impl Why {
    /// For the user: what is wrong, and what they can do about it.
    pub fn reason(self) -> &'static str {
        match self {
            Why::PlanLimit => {
                "your Claude plan is close to its limit; Delias stops at 80% and goes on once \
                 the limit resets"
            }
            Why::SignedOut => {
                "Claude Code is signed out, or its login has expired: run `claude` and sign in"
            }
            Why::Billed => {
                "Claude Code is signed in with a key or an account that may be billed per call, \
                 which Delias does not use unasked: sign in with a plan and run `delias setup`, \
                 or allow it with `delias setup --claude-code true`"
            }
            Why::NoLimits => {
                "Claude Code does not say how much of your plan is used, so Delias could not \
                 stop in time: `delias setup --claude-code true` goes on all the same"
            }
            Why::Refused => {
                "Claude Code was turned away; if it is the model, choose another with `delias \
                 setup --claude-code --model <MODEL>`"
            }
            Why::Outdated => {
                "this Claude Code did not understand a command Delias uses: run `claude update`"
            }
            Why::Slow => "Claude Code did not say within five seconds who is signed in",
            Why::Missing => {
                "Claude Code is not where it was: install it again, or connect another model \
                 with `delias setup --key <KEY>`"
            }
            Why::NotAFullPath => "DELIAS_CLAUDE has to be a full path to Claude Code",
        }
    }
}

/// Claude Code is not to be asked before `until` (unix seconds). Also the
/// error of a question that was not put, or was turned away for that reason:
/// it says nothing about the job that asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub why: Why,
    pub until: i64,
    /// Its own name for the error, when that tells more than `why`. Never its
    /// sentence, see `llm::error_code`.
    pub said: String,
}

impl std::fmt::Display for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.why.reason())?;
        if !self.said.is_empty() {
            write!(f, ". It said: {}", self.said.trim_end_matches('.'))?;
        }
        match self.why {
            Why::PlanLimit | Why::Billed | Why::NoLimits => Ok(()),
            _ => f.write_str(". Delias tries again every five minutes"),
        }
    }
}

impl std::error::Error for Held {}

struct State {
    held: Option<Held>,
    /// When the login was last looked at.
    login_at: i64,
}

/// One for the process: the queue and the save path each have a client of
/// their own, and spend one plan between them.
///
/// Known limit: a restarted daemon forgets it, and finds out again from its
/// first call.
static STATE: Mutex<State> = Mutex::new(State {
    held: None,
    login_at: 0,
});

/// Why nothing is asked of Claude Code right now, for whoever shows it.
pub fn held() -> Option<Held> {
    let held = STATE.lock().unwrap().held.clone()?;
    (held.why != Why::PlanLimit || held.until > now()).then_some(held)
}

fn hold(why: Why, seconds: i64, said: &str) -> Held {
    let held = Held {
        why,
        until: now().saturating_add(seconds),
        said: said.trim().chars().take(200).collect(),
    };
    let before = STATE.lock().unwrap().held.replace(held.clone());
    if before.is_none_or(|b| b.why != why) {
        tracing::warn!("extraction waits: {held}");
    }
    held
}

/// What another client has run into meanwhile stands.
fn forget_expired() {
    let mut state = STATE.lock().unwrap();
    state.held = state.held.take().filter(|h| now() < h.until);
}

#[cfg(unix)]
const NAMES: [&str; 1] = ["claude"];
/// The second is what npm's `claude.cmd` starts. The `.cmd` itself would not
/// do: a line break in an argument, which every prompt has, ends its command.
#[cfg(windows)]
const NAMES: [&str; 2] = [
    "claude.exe",
    "node_modules/@anthropic-ai/claude-code/bin/claude.exe",
];

/// The Claude Code to run: `DELIAS_CLAUDE` (a full path, or empty for none),
/// else where its installer puts it, else the first on PATH.
///
/// Known limit: the daemon goes by its own environment, so a `DELIAS_CLAUDE`
/// set only in the shell that ran `setup` is forgotten at the next start from
/// anywhere else.
pub fn binary() -> Result<PathBuf, Why> {
    if let Some(set) = std::env::var_os("DELIAS_CLAUDE") {
        let set = PathBuf::from(set);
        return match set.is_absolute() {
            #[cfg(windows)]
            true => program(set).ok_or(Why::Missing),
            #[cfg(unix)]
            true => Ok(set),
            false if set.as_os_str().is_empty() => Err(Why::Missing),
            false => Err(Why::NotAFullPath),
        };
    }
    // A unit test never spends the plan of whoever runs it.
    if cfg!(test) {
        return Err(Why::Missing);
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    crate::os::home()
        .map(|h| h.join(".local/bin"))
        .into_iter()
        .chain(std::env::split_paths(&path))
        .flat_map(|dir| NAMES.map(|name| dir.join(name)))
        .find(|p| p.is_absolute() && p.is_file())
        .ok_or(Why::Missing)
}

/// What to run for a path the user gave: npm's `claude` and `claude.cmd` are
/// scripts, and stand for the program beside them.
#[cfg(windows)]
fn program(set: PathBuf) -> Option<PathBuf> {
    let is =
        |part: Option<&std::ffi::OsStr>, what| part.is_some_and(|p| p.eq_ignore_ascii_case(what));
    if is(set.extension(), "exe") {
        return Some(set);
    }
    let npm = is(set.file_stem(), "claude").then(|| set.with_file_name(NAMES[1]));
    [Some(set.with_extension("exe")), npm]
        .into_iter()
        .flatten()
        .find(|p| p.is_file())
}

/// How Claude Code is signed in, as far as it matters here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    /// A claude.ai plan: calls count against its limits and cost nothing more.
    Plan,
    /// A key, a token, a gateway or a cloud account: each call is billed.
    Billed,
    Out,
}

/// Ask Claude Code who is signed in. Local and free, about 0.1 s.
pub fn login(home: &Path, deadline: Duration) -> Result<Login, Why> {
    let mut cmd = command(&binary()?, home);
    cmd.args(["auth", "status"]);
    let said = match run(cmd, "", deadline, |_| false) {
        Ok(Some((out, _))) => serde_json::from_str::<Value>(&out).map_err(|_| Why::Outdated)?,
        Ok(None) => return Err(Why::Slow),
        Err(_) => return Err(Why::Missing),
    };
    login_in(&said, behind_a_gateway())
}

/// Who is signed in, or why that is no login to use. `asked_for`: the user
/// said to use it whatever it is.
pub fn usable(home: &Path, asked_for: bool, deadline: Duration) -> Result<Login, Why> {
    match login(home, deadline)? {
        Login::Out => Err(Why::SignedOut),
        Login::Billed if !asked_for => Err(Why::Billed),
        login => Ok(login),
    }
}

fn login_in(said: &Value, gateway: bool) -> Result<Login, Why> {
    let plan = said["subscriptionType"].as_str().unwrap_or_default();
    Ok(match said["loggedIn"].as_bool() {
        None => return Err(Why::Outdated),
        Some(false) => Login::Out,
        Some(true)
            if !gateway
                && said["authMethod"] == "claude.ai"
                && said["apiProvider"] == "firstParty"
                && PLANS.contains(&plan) =>
        {
            Login::Plan
        }
        Some(true) => Login::Billed,
    })
}

/// Whether Claude Code is pointed at somewhere other than Anthropic, which
/// `auth status` does not mention.
///
/// Known limit: one set by an administrator (managed settings) is not seen.
fn behind_a_gateway() -> bool {
    let set = std::env::var("ANTHROPIC_BASE_URL").ok().or_else(|| {
        let text = crate::os::read_text(&Config::claude_settings_path()).ok()?;
        let settings: Value = serde_json::from_str(&text).ok()?;
        Some(settings["env"]["ANTHROPIC_BASE_URL"].as_str()?.to_string())
    });
    set.is_some_and(|url| !url.is_empty() && !url.starts_with("https://api.anthropic.com"))
}

/// Names that describe the Claude Code session a daemon happened to be
/// started from, and keys that would be billed. `CLAUDE_CONFIG_DIR` and
/// `CLAUDE_CODE_OAUTH_TOKEN` stay: they say whose login it is.
fn not_for_the_child(name: &str) -> bool {
    // Windows does not tell `path` from `PATH`.
    let name = &*match cfg!(windows) {
        true => name.to_ascii_uppercase(),
        false => name.to_string(),
    };
    [
        "CLAUDECODE",
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "AI_AGENT",
        "CLAUDE_PID",
        "CLAUDE_JOB_DIR",
        "CLAUDE_EFFORT",
        "CLAUDE_CODE_ENTRYPOINT",
        "CLAUDE_CODE_EXECPATH",
        "CLAUDE_CODE_SSE_PORT",
    ]
    .contains(&name)
        || [
            "CLAUDE_CODE_SESSION_",
            "CLAUDE_CODE_CHILD_",
            "CLAUDE_CODE_MESSAGING_",
            "CLAUDE_CODE_RETRY_",
            "CLAUDE_CODE_HOST_",
            "CLAUDE_CODE_STARTER_",
        ]
        .iter()
        .any(|p| name.starts_with(p))
}

fn command(bin: &Path, home: &Path) -> Command {
    let mut cmd = Command::new(bin);
    // Never a project's directory: a wrapper named `claude` may pick a login
    // by where it is run.
    cmd.current_dir(if home.is_dir() {
        home.to_path_buf()
    } else {
        std::env::temp_dir()
    });
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(not_for_the_child) {
            cmd.env_remove(&name);
        }
    }
    // Its own ten retries outlast our deadline, so being offline looked like
    // a call that hung. The queue has retries of its own.
    cmd.env("CLAUDE_CODE_MAX_RETRIES", "2");
    // `outgoing` leaves it no `@file` to open; this leaves it no opening.
    cmd.env("CLAUDE_CODE_DISABLE_ATTACHMENTS", "1");
    cmd
}

/// The sign an `@` is sent as, and read back from.
const AT: &str = "\u{fe6b}";

/// A question as text and nothing else. In what it is given, `claude -p`
/// replaces `@path` with that file or folder, takes `@agent-<name>` as an
/// instruction, and runs a `/command` the text begins with. Checked with
/// 2.1.350: it reads no other sign that way, nor a `/` after a line break.
///
/// Known limit: an `AT` the conversation already had comes back as an `@`.
fn outgoing(text: &str) -> String {
    let text = text.replace('@', AT);
    match text.starts_with('/') {
        true => format!("\n{text}"),
        false => text,
    }
}

/// The answer with every `@` back in its place.
fn incoming(answer: &Value) -> Result<Value> {
    Ok(serde_json::from_str(&answer.to_string().replace(AT, "@"))?)
}

/// The process groups running now; `None` once the daemon is stopping.
static RUNNING: Mutex<Option<Vec<Group>>> = Mutex::new(Some(Vec::new()));

/// One group in `RUNNING`, for as long as it runs.
struct Running(Group);

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(groups) = RUNNING.lock().unwrap().as_mut() {
            groups.retain(|g| *g != self.0);
        }
    }
}

/// End every Claude Code still running and start no other: the daemon stops.
/// Whoever was waiting for an answer waits on until the process is gone
/// (`stopping`), so the job is the daemon's to put back.
///
/// Known limit: a daemon that is killed ends none, except on Windows; each runs
/// out its one call.
pub fn stop_all() {
    for group in RUNNING.lock().unwrap().take().unwrap_or_default() {
        group.kill();
    }
}

/// Never returns: an answer of any kind would be acted on, and "nobody could
/// be asked" stores a memory unchecked.
fn stopping() -> ! {
    loop {
        std::thread::park();
    }
}

/// Run it with `input` on stdin: stdout and stderr, or `None` past the
/// deadline, when it and everything it started are killed. The same end, at
/// once, for one that prints a line `unwanted` picks.
pub fn run(
    mut cmd: Command,
    input: &str,
    timeout: Duration,
    unwanted: impl Fn(&str) -> bool + Send + 'static,
) -> std::io::Result<Option<(String, String)>> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, running) = {
        // Held across the start, so that `stop_all` misses no one.
        let mut groups = RUNNING.lock().unwrap();
        let Some(groups) = groups.as_mut() else {
            drop(groups);
            stopping()
        };
        let (child, group) = crate::os::start_group(&mut cmd)?;
        groups.push(group.clone());
        (child, Running(group))
    };
    let group = running.0.clone();
    // Each pipe on a thread of its own: a child that fills one while we are
    // busy with another would wait for us for ever.
    let mut stdin = child.stdin.take().expect("piped");
    let input = input.as_bytes().to_vec();
    std::thread::spawn(move || stdin.write_all(&input));
    let its = group.clone();
    let out = drain(child.stdout.take().expect("piped"), move |line| {
        if unwanted(line) {
            its.kill();
        }
    });
    let err = drain(child.stderr.take().expect("piped"), |_| ());

    let started = Instant::now();
    let finished = loop {
        if child.try_wait()?.is_some() {
            break true;
        }
        if started.elapsed() >= timeout {
            group.kill();
            child.wait()?;
            break false;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // Something it left running may still hold the pipes open.
    let read = |pipe: std::sync::mpsc::Receiver<Vec<u8>>| {
        let grace = Duration::from_secs(1);
        let bytes = pipe.recv_timeout(grace).or_else(|_| {
            group.kill();
            pipe.recv_timeout(grace)
        });
        String::from_utf8_lossy(&bytes.unwrap_or_default()).into_owned()
    };
    let said = (read(out), read(err));
    if RUNNING.lock().unwrap().is_none() {
        stopping();
    }
    Ok(finished.then_some(said))
}

fn drain(
    pipe: impl Read + Send + 'static,
    each_line: impl Fn(&str) + Send + 'static,
) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut pipe = BufReader::new(pipe);
        let mut bytes = Vec::new();
        let mut from = 0;
        while pipe.read_until(b'\n', &mut bytes).is_ok_and(|n| n > 0) {
            each_line(&String::from_utf8_lossy(&bytes[from..]));
            from = bytes.len();
        }
        tx.send(bytes).ok();
    });
    rx
}

/// Seconds until it may be asked again, if this reply's account of the plan
/// says to stop: a limit at `STOP_AT` or past it, or one the request was
/// turned away for. The latest reset when there are several.
fn stop_for(limits: &Value) -> Option<i64> {
    // The event's own top level describes one window the same way; `claimed`
    // is the limit one model has to itself, in a spelling of its own.
    [limits, &limits["usageScopes"]["claimed"]]
        .into_iter()
        .chain(windows(limits))
        .filter(|w| {
            w["status"] == "rejected"
                || w["at_limit"] == true
                || w["utilization"].as_f64().is_some_and(|u| u >= STOP_AT)
        })
        .map(|w| {
            let resets = w["resetsAt"].as_i64().or(w["resets_at"].as_i64());
            resets.map_or(RECHECK, |at| at - now())
        })
        .max()
}

/// The plan's windows, five hours and seven days.
fn windows(limits: &Value) -> impl Iterator<Item = &Value> {
    let named = limits["unifiedWindows"].as_object();
    named.into_iter().flat_map(|w| w.values())
}

/// Is this the line that opens a run, naming a key it will be billed to?
fn opens_billed(line: &Value) -> bool {
    line["type"] == "system"
        && line["subtype"] == "init"
        && line["apiKeySource"].as_str().is_some_and(|s| s != "none")
}

/// What matters in a run's stream of JSON lines.
#[derive(Default)]
struct Stream {
    billed: bool,
    result: Option<Value>,
    limits: Value,
    /// The last error Claude Code named, such as `authentication_failed`.
    error: String,
}

fn read_stream(out: &str) -> Stream {
    let mut s = Stream::default();
    for mut line in out
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
    {
        match line["type"].as_str() {
            Some("result") => s.result = Some(line),
            Some("rate_limit_event") => s.limits = line["rate_limit_info"].take(),
            Some("assistant") => {
                s.error = line["error"].as_str().unwrap_or_default().to_string();
            }
            _ => s.billed |= opens_billed(&line),
        }
    }
    s
}

/// The model's answer in a result: what fitted the schema, or the JSON in
/// its text when no schema was sent.
fn answer(result: &Value) -> Result<Value> {
    match &result["structured_output"] {
        Value::Null => {
            let text = result["result"].as_str().unwrap_or_default();
            let said = llm::decode_leniently(text)
                .context("Claude Code returned text that is not JSON")?;
            incoming(&said)
        }
        fitted => incoming(fitted),
    }
}

pub struct ClaudeCode {
    model: String,
    timeout: Duration,
    home: PathBuf,
    /// The user said to use it (`delias setup --claude-code true`) whatever
    /// it is signed in with, and though it may not report limits.
    asked_for: bool,
}

impl ClaudeCode {
    pub fn within(model: String, timeout: Duration) -> Self {
        let config = Config::load();
        Self {
            model,
            timeout,
            asked_for: config.claude_code() == Some(true),
            home: config.home,
        }
    }

    /// Look at the login, and hold everything when it is not one to use.
    fn check_login(&self) -> Option<Held> {
        let deadline = LOGIN_DEADLINE.min(self.timeout);
        let usable = usable(&self.home, self.asked_for, deadline);
        STATE.lock().unwrap().login_at = now();
        match usable {
            Err(why) => Some(hold(why, RECHECK, "")),
            Ok(_) => {
                forget_expired();
                None
            }
        }
    }

    /// One question. The run's `result` line, or `Held` when it was not put
    /// or was turned away for a reason that is not its own.
    fn call(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<Value> {
        let started = Instant::now();
        if let Some(held) = self.waiting() {
            return Err(held.into());
        }
        // Who is signed in can change under a running daemon, and a plan
        // swapped for a key would be billed without anyone saying yes.
        let looked_at = STATE.lock().unwrap().login_at;
        if now() - looked_at >= RECHECK
            && let Some(held) = self.check_login()
        {
            return Err(held.into());
        }
        let bin = binary().map_err(|why| hold(why, RECHECK, ""))?;
        let mut cmd = command(&bin, &self.home);
        cmd.args(["-p", "--model", &self.model])
            // No hooks, no MCP servers, no CLAUDE.md: Delias's own hooks
            // would otherwise fire on Delias's own calls.
            .args(["--safe-mode", "--tools", ""])
            .args(["--system-prompt", system])
            .args(["--no-session-persistence", "--verbose"])
            .args(["--output-format", "stream-json"]);
        if let Some(schema) = schema {
            cmd.args(["--json-schema", &schema.to_string()]);
        }
        let asked_for = self.asked_for;
        let left = self.timeout.saturating_sub(started.elapsed());
        let ran = run(cmd, &outgoing(user), left, move |line| {
            !asked_for && serde_json::from_str(line).is_ok_and(|l| opens_billed(&l))
        });
        let Some((out, err)) = ran.context("starting Claude Code")? else {
            anyhow::bail!(
                "Claude Code timed out after {} s",
                self.timeout.as_secs_f32()
            );
        };

        let stream = read_stream(&out);
        if stream.billed && !asked_for {
            return Err(hold(Why::Billed, DISTRUST, "").into());
        }
        let stopped = stop_for(&stream.limits).map(|s| hold(Why::PlanLimit, s, ""));
        let Some(result) = stream.result else {
            if err.contains("unknown option") || err.contains("unknown command") {
                return Err(hold(Why::Outdated, RECHECK, "").into());
            }
            anyhow::bail!("Claude Code ended without an answer");
        };
        if result["is_error"] != true {
            let limited = windows(&stream.limits).any(|w| w["utilization"].is_number());
            if !limited && !asked_for && stopped.is_none() {
                // This one is paid for and kept; it is the next that waits.
                hold(Why::NoLimits, DISTRUST, "");
            }
            return Ok(result);
        }
        if let Some(held) = stopped {
            return Err(held.into());
        }
        let status = result["api_error_status"].as_u64();
        let named = |failed: String| llm::with_code(failed, &stream.error);
        if status == Some(401) || stream.error == "authentication_failed" {
            return Err(hold(Why::SignedOut, RECHECK, "").into());
        }
        if matches!(status, Some(402..=404)) || REFUSALS.contains(&stream.error.as_str()) {
            return Err(hold(
                Why::Refused,
                RECHECK,
                match llm::is_code(&stream.error) {
                    true => &stream.error,
                    false => "",
                },
            )
            .into());
        }
        // Worded for `extract::transient`, which reads the status, or that
        // there was none, to tell an outage from a fault of the job's own.
        match status {
            Some(code) => anyhow::bail!(named(format!("claude code api {code}"))),
            None if stream.error == "server_error" => {
                // The cause ends its sentence, in brackets: the name of an error,
                // or words, of which only what `transient` looks for is kept.
                let said = result["result"].as_str().unwrap_or_default();
                let cause = said.rsplit_once('(').map_or("", |(_, c)| c);
                let cause = cause.trim_end_matches(')');
                let words = cause.to_lowercase();
                let cause = match is_error_name(cause) {
                    true => Some(cause),
                    false => crate::extract::NOT_AN_OUTAGE
                        .into_iter()
                        .find(|w| words.contains(w)),
                };
                let cause = cause.map(|c| format!(": {c}")).unwrap_or_default();
                anyhow::bail!("calling Anthropic through Claude Code: no connection{cause}")
            }
            None => anyhow::bail!(named("Claude Code gave an error".into())),
        }
    }
}

/// `ECONNREFUSED` or `ConnectionRefused`, and not a word somebody said.
fn is_error_name(s: &str) -> bool {
    llm::is_code(s)
        && s.starts_with(|c: char| c.is_ascii_uppercase())
        && s.chars().filter(char::is_ascii_uppercase).count() > 1
}

impl Extractor for ClaudeCode {
    fn extract(&self, conversation: &str) -> Result<Vec<Extracted>> {
        let result = self.call(
            &llm::system_prompt(),
            conversation,
            Some(&llm::MEMORY_SCHEMA),
        )?;
        llm::note_usage(&result);
        llm::collect(&answer(&result)?)
    }

    /// `None` also when Claude Code is held, which is what it would be with
    /// no model at all.
    ///
    /// Known limit: so when a stretch's own reply reaches `STOP_AT`, what it
    /// said is stored without the check on where it sends things. And a
    /// stretch of more calls than one (a subagent's report beside the
    /// session's own words, or a switch of mode in it) that reaches it before
    /// the last is put back whole: those replies are dropped and paid for
    /// again after the reset, once per limit.
    fn ask(&self, system: &str, input: &str) -> Result<Option<Value>> {
        match self.call(system, input, None) {
            Ok(result) => answer(&result).map(Some),
            Err(e) if e.is::<Held>() => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn waiting(&self) -> Option<Held> {
        let (held, looked_at) = {
            let state = STATE.lock().unwrap();
            (state.held.clone(), state.login_at)
        };
        match held {
            Some(held) if now() < held.until => Some(held),
            // A window that has reset says nothing about the login.
            Some(held) if held.why == Why::PlanLimit => {
                forget_expired();
                None
            }
            None if looked_at != 0 => None,
            // Also at the daemon's start, before anything is asked: what it
            // waits for is then known, and said, from the beginning.
            _ => self.check_login(),
        }
    }

    fn describe(&self) -> String {
        format!("Claude Code ({})", self.model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(windows)]
    #[test]
    fn npm_s_script_stands_for_the_program_beside_it() {
        let dir = crate::store::scratch("delias-npm");
        let real = dir.join(NAMES[1]);
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        for file in [&real, &dir.join("claude.cmd"), &dir.join("own.exe")] {
            std::fs::write(file, "").unwrap();
        }
        for (set, runs) in [
            ("claude.cmd", Some(real.clone())),
            ("claude", Some(real)),
            ("own.exe", Some(dir.join("own.exe"))),
            ("own", Some(dir.join("own.exe"))),
            // Whatever it sets for `claude` would be lost.
            ("another.cmd", None),
        ] {
            assert_eq!(program(dir.join(set)), runs, "{set}");
        }
    }

    /// The shapes Claude Code 2.1.350 gave for each login.
    #[test]
    fn only_a_claude_plan_is_taken_unasked() {
        let said = |logged_in: bool, method: &str, provider: &str| {
            json!({ "loggedIn": logged_in, "authMethod": method, "apiProvider": provider,
                    "subscriptionType": "max" })
        };
        for (login, gateway, expected) in [
            (said(true, "claude.ai", "firstParty"), false, Login::Plan),
            (said(true, "claude.ai", "firstParty"), true, Login::Billed),
            (said(true, "api_key", "firstParty"), false, Login::Billed),
            (
                said(true, "api_key_helper", "firstParty"),
                false,
                Login::Billed,
            ),
            (
                said(true, "oauth_token", "firstParty"),
                false,
                Login::Billed,
            ),
            (said(true, "third_party", "bedrock"), false, Login::Billed),
            (said(false, "none", "firstParty"), false, Login::Out),
        ] {
            assert_eq!(login_in(&login, gateway), Ok(expected), "{login} {gateway}");
        }
        assert_eq!(login_in(&json!({}), false), Err(Why::Outdated));
        // A plan that can be billed by use, and one with no name.
        for plan in [json!("enterprise"), json!("something_new"), Value::Null] {
            let mut login = said(true, "claude.ai", "firstParty");
            login["subscriptionType"] = plan;
            assert_eq!(login_in(&login, false), Ok(Login::Billed), "{login}");
        }
    }

    /// The signs `claude -p` acts on do not reach it, and what it answers has
    /// them back.
    #[test]
    fn a_question_is_sent_as_text_and_answered_in_kind() {
        let said = "user: @config.json me@example.com \"@/etc/hosts\" @agent-Explore";
        let sent = outgoing(said);
        assert!(!sent.contains('@'), "{sent}");
        assert_eq!(incoming(&json!({ "a": [sent] })).unwrap()["a"][0], said);
        assert_eq!(outgoing("/compact"), "\n/compact");
        assert_eq!(outgoing("user: /compact"), "user: /compact");
    }

    #[test]
    fn extraction_stops_at_four_fifths_of_any_limit() {
        let (soon, later) = (now() + 1000, now() + 9000);
        let limits = |five: f64, seven: f64, status: &str| {
            json!({
                "status": status, "resetsAt": soon, "rateLimitType": "five_hour",
                "unifiedWindows": {
                    "five_hour": { "utilization": five, "resetsAt": soon, "status": status },
                    "seven_day": { "utilization": seven, "resetsAt": later, "status": "allowed" },
                },
            })
        };
        let stops = |limits: &Value, at: Option<i64>| {
            let found = stop_for(limits).map(|s| s + now());
            assert!(
                match (found, at) {
                    (Some(a), Some(b)) => (a - b).abs() <= 2,
                    (a, b) => a == b,
                },
                "{found:?}, not {at:?}: {limits}"
            );
        };
        stops(&limits(0.79, 0.79, "allowed"), None);
        stops(&limits(0.80, 0.1, "allowed"), Some(soon));
        stops(&limits(0.1, 0.80, "allowed"), Some(later));
        stops(&limits(0.95, 0.95, "allowed_warning"), Some(later));
        stops(&limits(0.5, 0.1, "rejected"), Some(soon));
        stops(&Value::Null, None);
        // The limit the asked model has to itself, and one of another model's.
        for (claimed, at) in [
            (
                json!({ "utilization": 0.85, "resets_at": later, "at_limit": false }),
                Some(later),
            ),
            (
                json!({ "utilization": 0.3, "resets_at": later, "at_limit": true }),
                Some(later),
            ),
            (
                json!({ "utilization": 0.3, "resets_at": later, "at_limit": false }),
                None,
            ),
        ] {
            let mut l = limits(0.1, 0.1, "allowed");
            l["usageScopes"] = json!({
                "claimed": claimed,
                "others": { "x": { "utilization": 0.99, "resets_at": later, "at_limit": true } },
            });
            stops(&l, at);
        }
    }

    /// A run that says at its start that a key pays for it is ended there.
    #[cfg(unix)]
    #[test]
    fn a_line_nobody_wants_ends_the_run() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "echo one; echo stop; sleep 600; echo three"]);
        let started = Instant::now();
        let (out, _) = run(cmd, "x", Duration::from_secs(20), |l| l.trim() == "stop")
            .unwrap()
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(out, "one\nstop\n");
    }

    /// A child that hangs is ended together with what it started, and its
    /// caller gets an answer by the deadline.
    #[cfg(unix)]
    #[test]
    fn a_hung_child_is_killed_with_its_children() {
        let dir = crate::store::scratch("delias-hung");
        let pids = dir.join("pids");
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(format!(
            "sleep 600 >/dev/null 2>&1 & echo $! $$ > '{}'; wait",
            pids.display()
        ));
        let started = Instant::now();
        assert_eq!(
            run(cmd, "x", Duration::from_millis(500), |_| false).unwrap(),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        let pids = std::fs::read_to_string(pids).unwrap();
        // SAFETY: signal 0 only asks whether the process exists.
        let alive = |pid: &str| unsafe { libc::kill(pid.parse().unwrap(), 0) == 0 };
        std::thread::sleep(Duration::from_millis(200));
        for pid in pids.split_whitespace() {
            assert!(!alive(pid), "{pid} outlived the deadline");
        }
    }

    /// One that answered and left something running with its pipes open is
    /// heard, and what it left is ended.
    #[cfg(unix)]
    #[test]
    fn what_an_answer_leaves_running_is_not_waited_for() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "sleep 600 & echo $!"]);
        let started = Instant::now();
        let (out, _) = run(cmd, "x", Duration::from_secs(20), |_| false)
            .unwrap()
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        let left: i32 = out.trim().parse().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        // SAFETY: signal 0 only asks whether the process exists.
        assert_ne!(unsafe { libc::kill(left, 0) }, 0, "{left} is still running");
    }

    /// A portion bigger than a pipe holds, to a child that writes as much
    /// before it reads any of it.
    #[cfg(unix)]
    #[test]
    fn a_big_portion_cannot_deadlock() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "head -c 300000 /dev/zero | tr '\\0' e >&2; cat"]);
        let big = "x".repeat(300_000);
        let (out, err) = run(cmd, &big, Duration::from_secs(20), |_| false)
            .unwrap()
            .unwrap();
        assert_eq!((out.len(), err.len()), (300_000, 300_000));
    }

    #[test]
    fn the_child_is_not_told_about_the_session_around_it() {
        for name in [
            "CLAUDECODE",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_SESSION_ID",
            "CLAUDE_CODE_ENTRYPOINT",
            "CLAUDE_CODE_MESSAGING_TOKEN",
        ] {
            assert!(not_for_the_child(name), "{name}");
        }
        for name in [
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_USE_BEDROCK",
            "HOME",
        ] {
            assert!(!not_for_the_child(name), "{name}");
        }
    }
}
