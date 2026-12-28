#!/usr/bin/env python3
"""The agent-writes mode on a real coding session, not a benchmark's.

A stretch of one of the user's own Claude Code sessions is replayed the way
it happened: its transcript is written line by line into a test daemon's
watch directory, and after every reply the hooks' question is put to the
daemon itself (`POST /api/stop`) — so the portions, the mark, the pause rules
and the link back to the stretch are the product's, not this script's. When
the daemon says a portion is due, the real agent — `claude -p`, on the
subscription the user works with — is shown the session so far, as it had it
in context, and the daemon's request word for word from src/hook.rs, and
saves through the real delias MCP server. What the stretch says after the
last request is lost, as it is live.

Then questions whose answers were decided in that stretch — written from the
project's own notes before anything was saved — are answered from recall
alone by bench/answer_real.py, the same way the extraction arm is answered.

  BENCH_E5_DIR=... python3 bench/agent_real.py --transcript <session.jsonl> \\
      --from <byte> --to <byte> --home <empty dir>
"""
import argparse, json, os, re, shutil, subprocess, time
import answer_real, locomo

HERE = os.path.dirname(os.path.abspath(__file__))
DELIAS = os.path.join(HERE, "..", "target", "release", "delias")
# `claude -p --model`, not a provider's model id: BENCH_CLI_MODEL means that
# one in bench/agent_writes.py, and mixing them sends a name neither accepts.
CLI_MODEL = os.environ.get("BENCH_CLI_MODEL", "sonnet")
# The harness's own turns, which the parser drops (src/transcript.rs).
# INJECTED_TAGS in src/transcript.rs, and nothing else: what the product
# keeps, this keeps, or the two arms read different sessions.
SCAFFOLDING = ("system-reminder", "local-command-stdout", "local-command-stderr",
               "task-notification", "function_results")


PREAMBLE = ("You are the coding agent in this session with the user, on the Delias project. "
            "Earlier in the session (tool calls left out):\n\n")
# Both harnesses mark the portion the same way, or they ask different
# questions and their numbers stop being comparable.
BOUNDARY = "Since Delias last asked you to save:"


def save_request():
    # A wording under test, before it is the one in the source.
    if os.environ.get("BENCH_SAVE_REQUEST"):
        return open(os.environ["BENCH_SAVE_REQUEST"]).read().strip()
    src = open(os.path.join(HERE, "..", "src", "hook.rs")).read()
    found = re.search(r'pub const SAVE_REQUEST: &str = "\\\n(.*?)";', src, re.S)
    if not found:
        raise SystemExit("SAVE_REQUEST is not where this reads it from; update the pattern")
    return re.sub(r"\\\n", "", found.group(1))


def strip_private(text):
    """What a person wrapped in `<private>` never leaves the parser."""
    return strip_tag(text, "private")


def truncate(text):
    """As src/transcript.rs truncates: the head, and the tail that holds the
    conclusion."""
    return text if len(text) <= 2000 else text[:1500] + "\n…\n" + text[-500:]


ACKS = ("ok", "okay", "done", "sure", "got it", "thanks", "yes", "no", "готово")


def is_noise(text, role):
    """As `salience` has it: an acknowledgement, or a turn that is nothing but
    folded code — and only from the agent. A short turn from the user is the
    user speaking, and the parser keeps it."""
    if role != "assistant":
        return False
    if text.strip().rstrip(".!·").lower() in ACKS:
        return True
    prose = " ".join(l for l in text.splitlines()
                     if not (l.lstrip().startswith("[") and l.rstrip().endswith("lines]")))
    return len(prose.strip()) < 40 and prose.strip() != text.strip()


def whole_lines(raw, start=1):
    """The range's whole entries: a head or tail cut mid-line is a fragment
    the parser drops, and the stretch would quietly begin or end elsewhere."""
    if start:
        cut = raw.find(b"\n")
        raw = raw[cut + 1:] if cut >= 0 else b""
    return raw[:raw.rfind(b"\n") + 1]


def speaker(line):
    """Who spoke in this entry, if anyone did.

    Salience does not come into it — the hook fires when the agent stops,
    whatever the user types next — but the harness writes plenty that is
    nobody speaking: a tool result and a subagent's report both arrive as
    entries of type "user", and so do reminders and command output. Taking
    those for turns would ask the daemon in the middle of a reply."""
    try:
        e = json.loads(line)
    except ValueError:
        return None
    if e.get("type") not in ("user", "assistant") or e.get("isSidechain") or e.get("isMeta"):
        return None
    c = (e.get("message") or {}).get("content")
    if isinstance(c, str):
        text = c
    else:
        blocks = [b.get("text", "") for b in c or []
                  if isinstance(b, dict) and b.get("type") == "text"]
        # A reply that ends on a tool call is still the agent speaking; a
        # tool result, written as an entry of type "user", is not.
        if not blocks:
            return e["type"] if e["type"] == "assistant" else None
        text = "\n".join(blocks)
    if e["type"] == "assistant":
        return "assistant"
    typed = without_scaffolding(text)
    if agent_report(text) and not typed:
        return "assistant"  # what a subagent found is the agent speaking
    # A compaction summary counts: the parser keeps it as a user entry and
    # the daemon counts its characters toward the portion.
    return "user" if typed else None


def turn(line):
    """The salient turn in one transcript line, or None — the user's own text
    and the agent's replies, no tool traffic, no harness scaffolding."""
    try:
        e = json.loads(line)
    except ValueError:
        return None
    if e.get("type") not in ("user", "assistant") or e.get("isSidechain") or e.get("isMeta"):
        return None
    c = (e.get("message") or {}).get("content")
    raw = c if isinstance(c, str) else "\n".join(
        b.get("text", "") for b in (c or []) if isinstance(b, dict) and b.get("type") == "text")
    role = e["type"]
    # The scaffolding first and the private spans after, in that order, as
    # src/transcript.rs has it — and the scaffolding only where it is
    # injected, which is the user's turn. A report counts only when it is all
    # the turn is: it arrives on its own, and what the agent found is the
    # agent speaking.
    report = agent_report(raw) if role == "user" else None
    cleaned = without_scaffolding(raw) if role == "user" else raw.strip()
    if report and not cleaned:
        text, role = strip_private(report), "assistant"
    else:
        text = strip_private(cleaned).strip()
        if not text:
            return None
    text = fold_code(text)
    if is_noise(text, role):
        return None
    return {"role": role, "text": truncate(text), "day": (e.get("timestamp") or "")[:10]}


def strip_tag(text, tag):
    """As src/transcript.rs strips a tag: the span, and everything after an
    opening tag that is never closed."""
    out = re.sub(rf"(?is)<{tag}>.*?</{tag}>", "", text)
    return re.split(rf"(?i)<{tag}>", out)[0]


def without_scaffolding(text):
    """The turn with the harness's own wrappers taken out, as `clean_user`
    does — a slash command leaving only the arguments the user typed."""
    for tag in SCAFFOLDING:
        text = strip_tag(text, tag)
    if "<command-name>" in text:
        args = re.search(r"(?is)<command-args>(.*?)</command-args>", text)
        return args.group(1).strip() if args else ""
    return text.strip()


def fold_code(text):
    """A fenced block over six lines becomes its shape, as `fold_code_blocks`
    folds it: the daemon never counts a diff toward a portion."""
    def fold(m):
        lines = m.group(2).splitlines()
        return m.group(0) if len(lines) <= 6 else f"[{m.group(1) or 'code'}: {len(lines)} lines]"
    return re.sub(r"(?s)```(\w*)\n(.*?)```", fold, text)


def agent_report(text):
    """A finished subagent's report, labelled as src/transcript.rs labels it."""
    note = re.search(r"(?s)<task-notification>(.*?)</task-notification>", text)
    if not note:
        return None
    summary = re.search(r"(?s)<summary>(.*?)</summary>", note.group(1))
    result = re.search(r"(?s)<result>(.*?)</result>", note.group(1))
    if not summary or not result:
        return None
    task = re.fullmatch(r'Agent "(.*)" finished', summary.group(1).strip(), re.S)
    if not task:
        return None
    body = "\n".join(l for l in result.group(1).splitlines() if not l.lstrip().startswith("[harness:"))
    body = body.strip()
    return f"[report from a subagent: {task.group(1)}]\n{body}" if body else None


def refuse_project_memory(cwd):
    """`claude -p` reads CLAUDE.md and AGENTS.md from the working directory
    and every directory above it, and ~/.claude/CLAUDE.md wherever it runs.
    This repo's AGENTS.md holds the answers to the very questions being asked,
    so a run underneath it would score recall it never did."""
    for user in ("~/.claude/CLAUDE.md", "~/.claude/AGENTS.md"):
        user = os.path.expanduser(user)
        if os.path.exists(user):
            raise SystemExit(f"{user} is read as memory in every session: "
                             "move it aside for the run")
    d = os.path.abspath(cwd)
    while True:
        for name in ("CLAUDE.md", "AGENTS.md", os.path.join(".claude", "CLAUDE.md")):
            if os.path.exists(os.path.join(d, name)):
                raise SystemExit(f"{os.path.join(d, name)} would be read as memory: "
                                 "run with --home outside any project")
        parent = os.path.dirname(d)
        if parent == d:
            return
        d = parent


def require_store(project):
    """The store on this port must be the one this arm built: `daemon start`
    is content with whatever already listens, and answering someone else's
    store — or an empty one — reports their number as this arm's."""
    status = locomo.api("/api/status")
    if not status["memories"]["total"] or project not in status["projects"]:
        raise SystemExit(f"the store on this port holds nothing for {project}: "
                         "wrong --home or --port, or the arm never ran")


def subscription_env():
    """The agent runs on the subscription, as the product's user does: a key
    in the environment would bill an API account instead. Nothing of a Claude
    Code session this runs inside either, and an `@path` in the conversation
    stays text."""
    env = {k: v for k, v in os.environ.items() if not k.startswith(("CLAUDE", "ANTHROPIC"))}
    return dict(env, CLAUDE_CODE_DISABLE_ATTACHMENTS="1")


def claude(prompt, model, cwd, extra=()):
    # A dropped connection is retried: a portion skipped for the network is
    # a portion the product would have saved.
    # Short, and few: a request's stretch is remembered for thirty minutes
    # (AGENT_ASK_TTL), and what the agent saves after that loses its link back
    # to the conversation. Better a portion retried into the next one than a
    # whole run of memories with nowhere to point.
    started = time.time()
    for attempt in range(2):
        try:
            # On stdin: a prompt holding a session is past what one
            # command-line argument may hold.
            r = subprocess.run(
                ["claude", "-p", "--model", model, "--setting-sources", "project",
                 # No transcript: the user's own daemon watches where it
                 # would be written.
                 "--no-session-persistence", "--output-format", "json", *extra],
                cwd=cwd, input=prompt, capture_output=True, text=True, timeout=300,
                env=subscription_env())
            out = json.loads(r.stdout)
        except subprocess.TimeoutExpired as e:
            out = {"is_error": True, "result": str(e)[:200]}
        except ValueError:
            # What `claude -p` said, not the decoder's words about column one.
            out = {"is_error": True, "result": (r.stderr or r.stdout)[-200:]}
        if not (out.get("is_error") or str(out.get("result", "")).startswith("API Error")):
            if time.time() - started > 500:
                # Past the window, what it saved has no link back to the
                # stretch; say so rather than let the arm score lower quietly.
                print("   slow request: these memories have no evidence behind them", flush=True)
            return out
        print(f"   retry {attempt + 1}: {str(out.get('result'))[:120]}", flush=True)
        time.sleep(20)
    raise RuntimeError("claude -p kept failing")


def replay(raw, tpath, proj, mcp, request):
    """Write the stretch as it happened, asking the daemon after every reply."""
    usage = {"in": 0, "cached": 0, "out": 0, "calls": 0, "usd": 0.0}
    history, since = [], 0  # the session so far, and where this portion starts
    with open(tpath, "wb", buffering=0) as f:
        spoke = None  # whose entry was last written, salient or not
        for line in [l for l in raw.split(b"\n") if l] + [None]:
            t = turn(line) if line is not None else None
            who = speaker(line) if line is not None else None
            # The hook fires when the agent stops, which is when the user
            # speaks next or the session ends — not between the pieces of one
            # reply, which Claude Code writes as several entries. (Known
            # limit: an entry that is only harness scaffolding does not count
            # as the user speaking here, so a stretch whose reply is followed
            # by one is asked about at the next real turn instead. Counting
            # them the other way asked mid-reply, which is worse.)
            ends_turn = (line is None or who == "user") and spoke == "assistant"
            if not ends_turn:
                # Written first, so the daemon counts it in its portion.
                if line is not None:
                    f.write(line + b"\n")
                    spoke = who or spoke
                if t:
                    history.append(t)
                continue
            # Asked before the user's next line exists, as it is live: that
            # line belongs to the portion after this one.
            due = locomo.api("/api/stop", {"path": tpath, "cwd": proj})["save"]
            if line is not None:
                f.write(line + b"\n")
                spoke = who or spoke
            upto = len(history)
            if t:
                history.append(t)
            if not due:
                continue
            said = "\n\n".join(f"[{h['day']}] {h['role']}: {h['text']}" for h in history[:since])
            portion = "\n\n".join(
                f"[{h['day']}] {h['role']}: {h['text']}" for h in history[since:upto])
            prompt = (PREAMBLE + (said or "(this is the start of the session)")
                      + "\n\n" + BOUNDARY + "\n\n" + portion + "\n\n---\n\n" + request)
            r = claude(prompt, CLI_MODEL, proj,
                       ["--mcp-config", mcp, "--strict-mcp-config",
                        # recall as well as remember: the request ends with
                        # "skip what is already saved", which the product's
                        # agent can check and this one must be able to too.
                        "--allowedTools", "mcp__delias__remember", "mcp__delias__recall",
                        # And nothing else: the session being replayed is full
                        # of paths into this repository, whose AGENTS.md holds
                        # the answers. What it saves must come from the
                        # conversation, not from reading the project.
                        "--tools", ""])
            since = upto
            u = r.get("usage") or {}
            usage["in"] += u.get("input_tokens", 0) + u.get("cache_creation_input_tokens", 0)
            usage["cached"] += u.get("cache_read_input_tokens", 0)
            usage["out"] += u.get("output_tokens", 0)
            usage["calls"] += 1
            usage["usd"] += r.get("total_cost_usd") or 0
            total = locomo.api("/api/status")["memories"]["total"]
            print(f"  request {usage['calls']}: {total} memories — "
                  f"{(r.get('result') or '')[-80:]!r}", flush=True)
    print(f"{len(history)} turns, {usage['calls']} requests; "
          f"{len(history) - since} turns after the last one", flush=True)
    if not usage["calls"]:
        # Silence here means the daemon never asked — an extraction model it
        # found, a pause, a mode that did not turn on — not an empty session.
        raise RuntimeError("the daemon asked for nothing: check /api/status")
    c = max(usage["calls"], 1)
    print(f"agent {CLI_MODEL}: {usage['in'] / c:.0f} in (+{usage['cached'] / c:.0f} cached), "
          f"{usage['out'] / c:.0f} out per request, ${usage['usd']:.2f} in all at API prices", flush=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--transcript", required=True)
    ap.add_argument("--from", dest="start", type=int, required=True)
    ap.add_argument("--to", dest="end", type=int, required=True)
    ap.add_argument("--home", required=True)
    ap.add_argument("--port", default="5761")
    ap.add_argument("--questions", default=os.path.join(HERE, "real-questions.json"))
    ap.add_argument("--answer-only", action="store_true",
                    help="the store is already built: only answer the questions")
    args = ap.parse_args()
    if args.end <= args.start:
        raise SystemExit("--to must be past --from")

    home = os.path.abspath(args.home)
    if not args.answer_only and os.path.exists(os.path.join(home, ".delias", "delias.db")):
        raise SystemExit(f"{home} already holds a store: use a fresh --home, "
                         "or --answer-only to answer from this one")
    proj = os.path.join(home, "delias-replay")
    # Its own repository, or `project::resolve` walks up to whichever one
    # contains it and the memories land under a project nothing searches.
    os.makedirs(os.path.join(proj, ".git"), exist_ok=True)
    tdir = os.path.join(home, ".claude", "projects", "-delias-replay")
    os.makedirs(tdir, exist_ok=True)
    tpath = os.path.join(tdir, "session.jsonl")
    with open(args.transcript, "rb") as f:
        # One byte back, so a range that starts exactly on an entry keeps it.
        f.seek(max(args.start - 1, 0))
        raw = whole_lines(f.read(args.end - args.start + (1 if args.start else 0)), args.start)

    # The key in the scratch home: on macOS a store's key otherwise goes to
    # the login Keychain, one item left behind per run.
    env = dict(os.environ, HOME=home, DELIAS_HOME=os.path.join(home, ".delias"),
               DELIAS_PORT=args.port, DELIAS_KEY_FILE=os.path.join(home, "key"))
    # The user's own agent folders, which the yes to history would read too.
    for name in ("CLAUDE_CONFIG_DIR", "CODEX_HOME"):
        env.pop(name, None)
    # No extraction in this arm, whatever is in the environment or listening
    # locally: only what the agent saves may reach the store.
    for k in ("ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY",
              "OPENROUTER_API_KEY", "GROQ_API_KEY", "DELIAS_EXTRACT_BASE_URL",
              "DELIAS_EXTRACT_API_KEY", "DELIAS_LOCAL_EMBED_MODEL", "DELIAS_EMBED_MODEL",
              "DELIAS_EMBED_DIMS"):
        env.pop(k, None)
    env["DELIAS_LOCAL_URL"] = ""
    env["DELIAS_CLAUDE"] = ""
    if not args.answer_only:
        # Already in place when only answering, and the variable need not be.
        os.makedirs(os.path.join(home, ".delias", "models"), exist_ok=True)
        e5 = os.environ["BENCH_E5_DIR"]
        # Lower case: `model_dir` looks the name up that way, and a capital
        # would have the daemon download the model again.
        dst = os.path.join(home, ".delias", "models", os.path.basename(e5).lower())
        if not os.path.exists(dst):
            shutil.copytree(e5, dst)
    mcp = os.path.join(home, "mcp.json")
    json.dump({"mcpServers": {"delias": {"command": os.path.abspath(DELIAS), "args": ["mcp"],
               "env": {"DELIAS_HOME": env["DELIAS_HOME"], "DELIAS_PORT": args.port,
                       "DELIAS_KEY_FILE": env["DELIAS_KEY_FILE"]}}}},
              open(mcp, "w"))

    refuse_project_memory(proj)
    subprocess.run([DELIAS, "daemon", "start"], env=env, check=True)
    # `daemon start` is content with whatever already listens on the port. A
    # daemon left from a run that was killed would answer for a store this one
    # never built — and would not have created ours.
    if not os.path.exists(os.path.join(home, ".delias", "delias.db")):
        raise SystemExit(f"another daemon holds port {args.port}: stop it, or pass --port")
    try:
        locomo.DELIAS = f"http://127.0.0.1:{args.port}"
        if not args.answer_only:
            # Standing in for the agent's MCP server starting up. The daemon
            # will not ask an agent to save until one has said hello, because
            # a hook reaches a session already open and the tools do not —
            # and this harness plays the agent without ever launching one.
            locomo.api("/api/mcp-ready", {})
            # What was said before this store was made is history, which is
            # read only after a yes.
            locomo.api("/api/history", {"distil": True})
            answered = locomo.api("/api/agent-writes", {"on": True})
            if answered.get("extraction"):
                # Both routes would write into this store, and the arm is
                # meant to measure one of them.
                raise SystemExit("this daemon has an extraction model: the arm would not be alone")
            replay(raw, tpath, proj, mcp, save_request())

        require_store(os.path.realpath(proj))
        locomo.wait_for_vectors(time.time(), 900, locomo.api("/api/status"))
        questions = json.load(open(args.questions))
        # The same answering as the extraction arm, from the same helper, or
        # the two arms drift apart without anyone noticing.
        answer_real.report(questions,
                           answer_real.ask(questions, os.path.realpath(proj), proj),
                           os.path.join(home, "results.json"))
    finally:
        # Left running, the next run would answer out of this store.
        subprocess.run([DELIAS, "daemon", "stop"], env=env)


if __name__ == "__main__":
    main()
