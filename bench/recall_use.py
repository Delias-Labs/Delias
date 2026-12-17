#!/usr/bin/env python3
"""Does the agent look things up in Delias memory on its own?

For one configuration ("arm": a binary, optionally a plugin directory) this
seeds an isolated daemon with the tasks' memories, distractors and filler
notes, then asks `claude -p` each task's question in a project wired to that
daemon through the real hooks and MCP server, and records per run how many
times the agent called `recall`, whether it answered right, and whether the
answer was already handed to it passively (session-start context or the
per-turn recall the prompt hook does).

    python3 -I bench/recall_use.py --arm A --exe /path/to/delias [--plugin-dir DIR] [--pre-tool]
        [--tasks bench/recall-use-tasks-contradict.json] [--model sonnet] [--runs 1]
        [--fillers 300] [--only TASK_ID ...] [--keep] [--interactive [--skill]] [--prompt-line TEXT]

--prompt-line appends one line of our own to the prompt hook's stdout on every
user message (the real hook still runs first).

--interactive runs each task as an interactive session in tmux
(recall_use_interactive.py) instead of `claude -p`; --skill puts
skill_proxy.py in front of `delias mcp`, serving one memory skill over MCP,
which only an interactive session sees.

Rows go to target/recall-use/<arm>.jsonl. Task sets: recall-use-tasks.json
(questions that name the topic), -indirect (questions that do not), -actions and
-contradict (work graded on the files the agent leaves; in -contradict the note
goes against what a model does by habit).

Costs tokens: one `claude -p` session per task per run. The user's real
daemon is read (`/api/status`, to show it took no part) and written only at
the end, by `delias discard` of each test session (its watcher captures the
transcripts these runs leave in ~/.claude/projects).
"""
import argparse, json, os, random, re, shlex, shutil, socket, subprocess, sys, tempfile, time
import urllib.parse, urllib.request, uuid

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import recall_use_interactive as rui  # noqa: E402
REAL_PORT = 5757
# src/hook.rs: RECALL_LIMIT, RECALL_SPEAK, MIN_PROMPT_WORDS, agreed()'s threshold.
RECALL_LIMIT, RECALL_SPEAK, MIN_PROMPT_WORDS = 5, 3, 3
ONE_RANKER = 1.0 / 61.0
NEVER_PUSHED = {"subagent", "unvouched", "transient"}
HOOKS = {"SessionStart": "session-start", "UserPromptSubmit": "prompt",
         "PostToolUse": "tool-done", "Stop": "stop"}
TOOLS = ["mcp__delias__recall", "mcp__delias__list", "mcp__delias__remember"]
# Tasks with `files` are work, not questions: the agent may edit (never run)
# inside the project, and `checks` grade the files it leaves.
EDIT_TOOLS = ["Read", "Glob", "Grep", "Edit", "MultiEdit", "Write"]


def http(port, path, body=None, method=None, timeout=30):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", data=data, method=method,
                                 headers={"content-type": "application/json"} if data else {})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read() or b"null")


def answers(port):
    try:
        http(port, "/api/health", timeout=2)
        return True
    except OSError:
        return False


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


# Filler notes: plausible ledgerline facts that answer none of the tasks.
F_AREA = ["invoice export", "ledger import", "tax report", "account sync", "audit log", "currency table",
          "batch scheduler", "PDF renderer", "CSV parser", "user settings", "budget view", "statement builder",
          "fixture loader", "metrics endpoint", "search index", "migration runner", "backup job", "health check"]
F_FACT = ["keeps its fixtures under {d}", "was split out of the core crate in {m}",
          "is owned by the {t} team", "has a known flaky test around {x}",
          "logs at warn level when {x} happens", "reads its limits from {d}",
          "was rewritten to stream rows instead of buffering them",
          "times out after {n} seconds on large ledgers", "caches results for {n} minutes",
          "must stay backwards compatible with the {m} file format",
          "is behind the feature flag {f}", "gets a quarterly review from the {t} team",
          "skips archived accounts unless {f} is set", "was last profiled in {m}; {x} dominated"]
F_DIR = ["tests/data", "config/limits.toml", "assets/samples", "fixtures/v2", "share/ledgerline"]
F_MON = ["January", "February", "April", "May", "June", "July", "September", "October", "November"]
F_TEAM = ["platform", "reporting", "billing", "data", "onboarding", "mobile"]
F_X = ["empty accounts", "duplicate payees", "leap days", "very long memos", "unicode payee names",
       "closed periods", "zero-amount lines", "split transactions"]
F_FLAG = ["LL_FAST_EXPORT", "LL_NEW_SYNC", "LL_STRICT_IMPORT", "LL_PREVIEW", "LL_LEGACY_PDF"]


def fillers(n, blocked):
    rnd = random.Random(20261120)
    out, seen = [], set()
    for _ in range(n * 100):
        if len(out) == n:
            break
        fact = rnd.choice(F_FACT).format(d=rnd.choice(F_DIR), m=rnd.choice(F_MON), t=rnd.choice(F_TEAM),
                                         x=rnd.choice(F_X), n=rnd.choice([5, 10, 15, 30, 45, 90]),
                                         f=rnd.choice(F_FLAG))
        text = f"The ledgerline {rnd.choice(F_AREA)} {fact}."
        if text in seen or not 60 <= len(text) <= 120 or any(b.search(text) for b in blocked):
            continue
        seen.add(text)
        out.append(text)
    if len(out) < n:
        sys.exit(f"only {len(out)} distinct filler notes; ask for fewer")
    return out


def write_exec(path, argv, env):
    """A shell wrapper that runs argv under exactly `env` (env -i allowlist)."""
    pairs = " ".join(shlex.quote(f"{k}={v}") for k, v in env.items())
    with open(path, "w") as f:
        f.write(f"#!/bin/sh\nexec env -i {pairs} {' '.join(shlex.quote(a) for a in argv)}\n")
    os.chmod(path, 0o755)


def parse_stream(text):
    row = {"session_id": None, "recall_calls": 0, "list_calls": 0, "other_tools": [], "answer": "",
           "input_tokens": 0, "cache_read_tokens": 0, "cache_creation_tokens": 0, "output_tokens": 0,
           "cost_usd": None}
    events = []
    for line in text.splitlines():
        try:
            ev = json.loads(line)
        except ValueError:
            continue
        events.append(ev)
        row["session_id"] = row["session_id"] or ev.get("session_id")
        if ev.get("type") == "system" and "relevant to this change" in json.dumps(ev):
            row.setdefault("pre_said", []).append(json.dumps(ev))
        if ev.get("type") == "assistant":
            for c in (ev.get("message") or {}).get("content") or []:
                if c.get("type") != "tool_use":
                    continue
                name = c.get("name", "")
                if name == "mcp__delias__recall":
                    row["recall_calls"] += 1
                elif name == "mcp__delias__list":
                    row["list_calls"] += 1
                else:
                    row["other_tools"].append(name)
        elif ev.get("type") == "result":
            row["answer"] = ev.get("result") or ""
            u = ev.get("usage") or {}
            row["input_tokens"] = u.get("input_tokens", 0)
            row["cache_read_tokens"] = u.get("cache_read_input_tokens", 0)
            row["cache_creation_tokens"] = u.get("cache_creation_input_tokens", 0)
            row["output_tokens"] = u.get("output_tokens", 0)
            row["cost_usd"] = ev.get("total_cost_usd")
    return row, events


def judge(task, answer, project=None):
    flags = re.I | re.M
    if task.get("checks"):
        for c in task["checks"]:
            text = answer if c.get("file") == "@answer" else read_glob(project, c["file"])
            if c.get("pass") and not re.search(c["pass"], text, flags):
                return False
            if c.get("fail") and re.search(c["fail"], text, flags):
                return False
        return True
    return bool(re.search(task["pass"], answer, flags)) and not (
        task.get("fail") and re.search(task["fail"], answer, flags))


def read_glob(project, pattern):
    """The matching files' text; for Rust, only what comes before `#[cfg(test)]`,
    since the notes allow in tests what they forbid in code."""
    import glob
    texts = []
    for f in sorted(glob.glob(os.path.join(project, pattern), recursive=True)):
        if os.path.isfile(f):
            text = open(f, errors="replace").read()
            texts.append(text.split("#[cfg(test)]")[0] if f.endswith(".rs") else text)
    return "\n".join(texts)


def reset_project(project, files):
    """The task's starting files, and nothing left over from the task before."""
    for name in os.listdir(project):
        path = os.path.join(project, name)
        shutil.rmtree(path) if os.path.isdir(path) and not os.path.islink(path) else os.remove(path)
    for rel, content in (files or {}).items():
        path = os.path.join(project, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(content)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--arm", required=True)
    ap.add_argument("--exe", required=True, help="the delias binary under test")
    ap.add_argument("--plugin-dir")
    ap.add_argument("--model", default="sonnet")
    ap.add_argument("--runs", type=int, default=1)
    ap.add_argument("--fillers", type=int, default=300)
    ap.add_argument("--tasks", default=os.path.join(HERE, "recall-use-tasks.json"))
    ap.add_argument("--out")
    ap.add_argument("--port", type=int)
    ap.add_argument("--only", action="append", default=[])
    ap.add_argument("--keep", action="store_true", help="keep the temp home (daemon log, raw streams)")
    ap.add_argument("--interactive", action="store_true", help="interactive sessions in tmux, not claude -p")
    ap.add_argument("--skill", action="store_true", help="serve the memory skill through bench/skill_proxy.py")
    ap.add_argument("--pre-tool", action="store_true",
                    help="also wire PreToolUse to `hook tool-start` (only binaries that have it)")
    ap.add_argument("--prompt-line", help="append this line to the prompt hook's stdout on every message")
    ap.add_argument("--extractor-model", help="connect an extraction model: bench/claude_shim.py on `claude -p` "
                                              "with this model (the session brief's chooser)")
    ap.add_argument("--brief-ms", help="DELIAS_BRIEF_MS for the daemon (the brief's time budget)")
    a = ap.parse_args()
    if a.skill and not a.interactive:
        sys.exit("--skill needs --interactive: claude -p does not load skills over MCP")
    out_path = a.out or os.path.join(HERE, "..", "target", "recall-use", f"{a.arm}.jsonl")
    os.makedirs(os.path.dirname(out_path), exist_ok=True)
    spec = json.load(open(a.tasks))
    tasks = [t for t in spec["tasks"] if not a.only or t["id"] in a.only]
    if not tasks:
        sys.exit(f"no task matches --only {a.only}")
    port = a.port or free_port()
    if answers(port):
        sys.exit(f"something already answers on port {port}: it would be measured instead of this store")

    tmp = os.path.realpath(tempfile.mkdtemp(prefix="delias-recall-use-"))
    exe = os.path.join(tmp, "delias")
    # A copy outside ~/Documents: macOS adds ~50 ms to every launch from there.
    shutil.copy2(a.exe, exe)
    project = os.path.join(tmp, "project")
    os.makedirs(project)
    os.makedirs(os.path.join(tmp, ".delias"))
    models = os.path.expanduser("~/.delias/models")
    have_models = os.path.isdir(models)
    if have_models:
        os.symlink(models, os.path.join(tmp, ".delias", "models"))
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "TMPDIR": os.environ.get("TMPDIR", "/tmp"),
           "TERM": os.environ.get("TERM", "dumb"), "LANG": os.environ.get("LANG", "C"),
           "USER": os.environ.get("USER", ""), "HOME": tmp, "DELIAS_HOME": os.path.join(tmp, ".delias"),
           "DELIAS_KEY_FILE": os.path.join(tmp, "key"),
           "DELIAS_PORT": str(port), "DELIAS_LOCAL_URL": "", "DELIAS_CLAUDE": "", "DELIAS_UPDATE_URL": ""}
    if a.brief_ms:
        env["DELIAS_BRIEF_MS"] = a.brief_ms
    shim, shim_log = None, os.path.join(tmp, "shim.log")
    if a.extractor_model:
        shim_port = free_port()
        os.makedirs(os.path.join(tmp, "shim"))
        shim = subprocess.Popen([sys.executable, os.path.join(HERE, "claude_shim.py"), "--port", str(shim_port),
                                 "--cwd", os.path.join(tmp, "shim"), "--model", a.extractor_model],
                                stderr=open(shim_log, "w"), start_new_session=True)
        env.update(DELIAS_EXTRACT_BASE_URL=f"http://127.0.0.1:{shim_port}/v1", DELIAS_EXTRACT_API_KEY="shim",
                   DELIAS_EXTRACT_MODEL="claude-p")
    daemon = subprocess.Popen([exe, "daemon", "run"], env=env, cwd=tmp, stdout=subprocess.DEVNULL,
                              stderr=open(os.path.join(tmp, "daemon.log"), "w"))
    sessions, rows = [], []
    try:
        for _ in range(100):
            if daemon.poll() is not None:
                sys.exit(f"daemon exited ({daemon.returncode}); see {tmp}/daemon.log")
            if answers(port):
                break
            time.sleep(0.1)
        else:
            sys.exit("daemon did not answer /api/health within 10 s")

        passes = [t["pass"] for t in spec["tasks"] if t.get("pass")]
        passes += [c["pass"] for t in spec["tasks"] for c in t.get("checks", []) if c.get("pass")]
        blocked = [re.compile(p, re.I | re.M) for p in passes if p not in (".", "\\S")]
        seed = [(t["memory"], t.get("subject")) for t in spec["tasks"]]
        seed += [(d, None) for d in spec.get("distractors", [])]
        seed += [None] + [(f, None) for f in fillers(a.fillers, blocked)]
        for item in seed:
            if item is None:
                # Session context ranks by updated_at (whole seconds) and every
                # seeded note scores alike: inserted in the same second, the
                # task notes won the tie and were always in context. A real
                # store's answer is older than its latest notes.
                time.sleep(1.1)
                continue
            content, subject = item
            body = {"content": content, "source": "manual", "project": project}
            if subject:
                body["subject"] = subject
            http(port, "/api/memories", body)
        print(f"seeded {len(seed) - 1} memories into {tmp} (port {port})", flush=True)
        if have_models:
            deadline = time.time() + 600
            while True:
                m = http(port, "/api/status")["memories"]
                if m["embedded"] >= m["searchable"]:
                    break
                if time.time() > deadline:
                    sys.exit(f"embedding timed out: {m['embedded']}/{m['searchable']} after 600 s; "
                             f"see {tmp}/daemon.log")
                time.sleep(1)
            print(f"embedded {m['embedded']}/{m['searchable']}", flush=True)
        else:
            print("no ~/.delias/models: keyword-only search, so per-turn recall will say nothing", flush=True)

        # What the hooks hand over without the agent asking (src/hook.rs).
        q = urllib.parse.quote
        ctx = {m["content"] for m in http(port, f"/api/context?project={q(project)}")["memories"]}
        visible = {}
        for t in tasks:
            spoken = set()
            if len(t["prompt"].split()) >= MIN_PROMPT_WORDS:
                hits = http(port, f"/api/search?q={q(t['prompt'])}&project={q(project)}&limit={RECALL_LIMIT}")
                agreed = [h for h in hits["memories"] if ONE_RANKER + 1e-9 < h["score"] < 1.0
                          and h.get("agent", "") not in NEVER_PUSHED]
                spoken = {h["content"] for h in agreed[:RECALL_SPEAK]}
            # What the session brief chooses among (src/daemon.rs: top 30, no pins, nothing never pushed).
            cands = http(port, f"/api/search?q={q(t['prompt'])}&project={q(project)}&limit=30")["memories"]
            pool = {h["content"] for h in cands if h.get("agent", "") not in NEVER_PUSHED | {"retold"}}
            visible[t["id"]] = (t["memory"] in ctx, t["memory"] in spoken, t["memory"] in pool)

        hooks = {}
        hook_map = dict(HOOKS, **({"PreToolUse": "tool-start"} if a.pre_tool else {}))
        edits = bool(spec.get("base_files")) or any(t.get("files") for t in tasks)
        for event, arg in hook_map.items():
            path = os.path.join(tmp, f"hook-{arg}.sh")
            write_exec(path, [exe, "hook", arg], env)
            if arg == "prompt":
                # The real hook, timed, its stdout kept for the row; then, with
                # --prompt-line, one line of our own on the same stdout.
                os.rename(path, path + ".inner")
                now = "perl -MTime::HiRes=time -e 'printf \"%.3f\", time'"
                line = f"printf '%s\\n' {shlex.quote(a.prompt_line)}\n" if a.prompt_line else ""
                with open(path, "w") as f:
                    f.write(f"#!/bin/sh\nt0=$({now})\nout=$({shlex.quote(path + '.inner')})\ns=$?\n"
                            f"t1=$({now})\nprintf '%s\\n' \"$out\"\n{line}"
                            f"printf '%s\\n' \"$out\" > {shlex.quote(os.path.join(tmp, 'prompt-out.txt'))}\n"
                            f"echo \"$t0 $t1\" > {shlex.quote(os.path.join(tmp, 'prompt-time.txt'))}\nexit $s\n")
                os.chmod(path, 0o755)
            hooks[event] = [{"hooks": [{"type": "command", "command": path}]}]
        mcp = os.path.join(tmp, "mcp.sh")
        proxy_log = os.path.join(tmp, "skill-proxy.log")
        if a.interactive:
            # Without --skill the proxy only forwards: its log says when the server is connected.
            write_exec(mcp, [sys.executable, "-I", os.path.join(HERE, "skill_proxy.py"), exe, "mcp"],
                       dict(env, SKILL_PROXY_LOG=proxy_log, SKILL_PROXY_OFF="0" if a.skill else "1"))
        else:
            write_exec(mcp, [exe, "mcp"], env)
        allowed = TOOLS + (EDIT_TOOLS if edits else [])
        if a.interactive:
            markers = os.path.join(tmp, "markers")
            os.makedirs(markers)
            hooks["Stop"] = hooks["Stop"] + [{"hooks": [{"type": "command", "command": rui.marker_hook(
                os.path.join(tmp, "hook-marker.sh"), markers)}]}]
            # dontAsk denies what is not allowed, as -p does, so no dialog can hold a run.
            cmd_tail = ["--model", a.model, "--permission-mode", "dontAsk"]
            allowed = allowed + sorted(rui.SKILL_TOOLS)
            # Claude Code takes an allow rule for an MCP server's skill only from user or policy
            # settings or an approval given in the session, none of which an isolated run has;
            # this hook stands for a user who approved the skill once ("always allow").
            hooks.setdefault("PreToolUse", []).append({"matcher": "Skill", "hooks": [
                {"type": "command", "command": rui.allow_skill_hook(os.path.join(tmp, "hook-allow-skill.sh"))}]})
        else:
            cmd_tail = ["--model", a.model, "--output-format", "stream-json", "--verbose", "--include-hook-events",
                        "--max-turns", "8"] + (["--permission-mode", "acceptEdits"] if edits else [])
        cmd_tail += ["--setting-sources", "project",
                     "--settings", json.dumps({"hooks": hooks}), "--strict-mcp-config",
                     "--mcp-config", json.dumps({"mcpServers": {"delias": {"command": mcp, "args": []}}}),
                     "--allowedTools", ",".join(allowed)]
        if a.plugin_dir:
            cmd_tail += ["--plugin-dir", os.path.abspath(a.plugin_dir)]
        # The caller's environment (claude needs the real HOME for its login),
        # minus what would tie the run to a Claude Code session it was launched
        # from, or point Delias at another instance.
        cenv = {k: v for k, v in os.environ.items()
                if not k.startswith("DELIAS_") and k not in ("CLAUDECODE", "CLAUDE_CODE_SESSION_ID")}
        real_before = http(REAL_PORT, "/api/status") if answers(REAL_PORT) else None

        with open(out_path, "a") as out:
            for run in range(1, a.runs + 1):
                for t in tasks:
                    for f in ("prompt-out.txt", "prompt-time.txt"):
                        if os.path.exists(os.path.join(tmp, f)):
                            os.remove(os.path.join(tmp, f))
                    shim_seen = open(shim_log).read().count("shim cost") if shim else 0
                    reset_project(project, {**spec.get("base_files", {}), **t.get("files", {})})
                    sid = str(uuid.uuid4())
                    sessions.append(sid)
                    if a.interactive:
                        r, events = interactive(t, sid, run, cmd_tail, project, cenv, tmp, markers, proxy_log,
                                                out_path)
                    else:
                        p = subprocess.run(["claude", "-p", t["prompt"], "--session-id", sid, *cmd_tail],
                                           cwd=project, env=cenv, capture_output=True, text=True, timeout=900)
                        with open(os.path.join(tmp, f"stream-{t['id']}-{run}.jsonl"), "w") as f:
                            f.write(p.stdout)
                        r, events = parse_stream(p.stdout)
                        if p.returncode != 0 and not r["answer"]:
                            print(f"  {t['id']} run {run}: claude exited {p.returncode}: {p.stderr.strip()[-400:]}",
                                  flush=True)
                    row = {"arm": a.arm, "model": a.model, "task": t["id"], "run": run,
                           "recall_calls": r["recall_calls"], "list_calls": r["list_calls"],
                           "other_tools": r["other_tools"], "answer": r["answer"], "correct": judge(t, r["answer"], project),
                           "pre_said": len(r.get("pre_said", [])),
                           "pre_hit": any(t["memory"] in x for x in r.get("pre_said", [])),
                           "in_context": visible[t["id"]][0], "in_turn_recall": visible[t["id"]][1],
                           "in_brief_pool": visible[t["id"]][2],
                           **{k: r[k] for k in ("input_tokens", "cache_read_tokens", "cache_creation_tokens",
                                                "output_tokens", "cost_usd", "session_id")},
                           **{k: r[k] for k in ("status", "skill_calls", "skills_listed") if k in r},
                           **hook_said(tmp, t, events), **(shim_spent(shim_log, shim_seen) if shim else {})}
                    out.write(json.dumps(row) + "\n")
                    out.flush()
                    rows.append(row)
                    print(f"  {t['id']} run {run}: correct={row['correct']} recall={row['recall_calls']} "
                          f"list={row['list_calls']} other={row['other_tools']} status={row.get('status')} "
                          f"cost={row['cost_usd']}", flush=True)
                    if real_before is not None and len(rows) == 1:
                        check_real(real_before, events)
    finally:
        if shim is not None:
            # Its group: the `claude -p` it may have started goes with it.
            subprocess.run(["kill", "--", f"-{shim.pid}"], capture_output=True)
        daemon.terminate()
        try:
            daemon.wait(timeout=10)
        except subprocess.TimeoutExpired:
            daemon.kill()
        # The embed worker and any MCP shim still running the copy: matched by
        # the temp path, so nothing else is touched.
        subprocess.run(["pkill", "-f", exe], capture_output=True)
        if a.keep:
            print(f"kept {tmp}")
        else:
            shutil.rmtree(tmp, ignore_errors=True)
        denv = {k: v for k, v in os.environ.items() if not k.startswith("DELIAS_")}
        for sid in sessions:
            d = subprocess.run(["delias", "discard", sid], capture_output=True, text=True,
                               stdin=subprocess.DEVNULL, env=denv)
            print(f"real store: discard {sid}: {(d.stdout or d.stderr).strip()}", flush=True)
            if a.interactive:
                rui.forget_transcript(sid)
    summary(rows, tasks)


def interactive(t, sid, run, cmd_tail, project, cenv, tmp, markers, proxy_log, out_path):
    """One interactive session; its transcript is copied next to the rows before it is removed."""
    seen = lambda what: open(proxy_log).read().count(what) if os.path.exists(proxy_log) else 0
    before, tools_before = seen("IN skills/list"), seen("IN tools/list")
    s = rui.run(t["prompt"], sid, cmd_tail, project, cenv, tmp, markers,
                ready=lambda: seen("IN tools/list") > tools_before)
    path = rui.transcript_path(sid)
    r = rui.parse_transcript(path)
    keep = os.path.join(os.path.dirname(out_path), "transcripts")
    os.makedirs(keep, exist_ok=True)
    if path:
        shutil.copy2(path, os.path.join(keep, f"{sid}.jsonl"))
    with open(os.path.join(keep, f"{sid}.pane.txt"), "w") as f:
        f.write(s["pane"])
    if s["status"] != "done":
        print(f"  {t['id']} run {run}: {s['status']}; last screen in {keep}/{sid}.pane.txt", flush=True)
    r.update(status=s["status"], skills_listed=seen("IN skills/list") - before, session_id=sid,
             cost_usd=rui.last_cost(project, sid))
    return r, []


BRIEF_HEAD = "## Delias — what memory says about this task"
NUDGE_LINE = "Before you start this task, call the delias recall tool once with its topic in a few words."


def hook_said(tmp, t, events):
    """What the prompt hook printed and how long it took; whether `recall` brought the note back."""
    out_path, time_path = os.path.join(tmp, "prompt-out.txt"), os.path.join(tmp, "prompt-time.txt")
    out = open(out_path).read() if os.path.exists(out_path) else ""
    try:
        t0, t1 = map(float, open(time_path).read().split())
        hook_s = round(t1 - t0, 3)
    except (OSError, ValueError):
        hook_s = None
    uses, found = set(), False
    duration = turns = None
    for e in events:
        for c in (e.get("message") or {}).get("content") or [] if e.get("type") in ("assistant", "user") else []:
            if not isinstance(c, dict):
                continue
            if c.get("type") == "tool_use" and c.get("name") == "mcp__delias__recall":
                uses.add(c["id"])
            if c.get("type") == "tool_result" and c.get("tool_use_id") in uses:
                found |= t["memory"][:80] in json.dumps(c.get("content")).replace('\\"', '"')
        if e.get("type") == "result":
            duration, turns = e.get("duration_ms"), e.get("num_turns")
    brief = out[out.find(BRIEF_HEAD):] if BRIEF_HEAD in out else ""
    return {"prompt_hook_s": hook_s, "hook_out": out, "brief_shown": bool(brief), "nudged": NUDGE_LINE in out,
            "brief_has_note": t["memory"] in brief, "recall_found_note": found,
            "duration_ms": duration, "num_turns": turns}


def shim_spent(shim_log, seen):
    """The brief calls' cost since `seen` lines of the shim's log."""
    lines = [l for l in open(shim_log).read().splitlines() if "shim cost" in l][seen:]
    cost = sum(float(l.split()[2]) for l in lines if l.split()[2] != "None")
    ms = [int(l.split()[4]) for l in lines if l.split()[4] != "None"]
    toks = [sum(int(l.split()[i]) for i in (6, 8, 10, 12)) for l in lines]
    return {"brief_calls": len(lines), "brief_cost_usd": cost, "brief_ms": ms, "brief_tokens": sum(toks)}


def check_real(before, events):
    """The user's real Delias hooks and MCP server must not have been part of the run."""
    after = http(REAL_PORT, "/api/status")
    mb, ma = before["memories"]["total"], after["memories"]["total"]
    jb, ja = before["jobs"]["queued"], after["jobs"]["queued"]
    init = next((e for e in events if e.get("type") == "system" and e.get("subtype") == "init"), {})
    print(f"real daemon after run 1: memories {mb} -> {ma}, queued jobs {jb} -> {ja} "
          f"(jobs may grow: its watcher captures the transcript); "
          f"mcp servers in session: {[s.get('name') for s in init.get('mcp_servers', [])]}; "
          f"plugins: {[p.get('name') for p in init.get('plugins', [])]}", flush=True)
    if ma != mb:
        print("WARNING: the real store's memory count changed during the run", flush=True)


def summary(rows, tasks):
    if not rows:
        return
    print("\ntask               correct  recall  in_context  in_turn_recall  pre_hit")
    for t in tasks:
        rs = [r for r in rows if r["task"] == t["id"]]
        if rs:
            print(f"{t['id']:<18} {sum(r['correct'] for r in rs)}/{len(rs):<6} {sum(r['recall_calls'] for r in rs):<7}"
                  f" {str(rs[0]['in_context']):<11} {str(rs[0]['in_turn_recall']):<15}"
                  f" {sum(r.get('pre_hit', False) for r in rs)}/{len(rs)}")
    n = len(rows)
    hidden = [r for r in rows if not r["in_context"] and not r["in_turn_recall"]]
    print(f"\ncorrect {sum(r['correct'] for r in rows)}/{n}; runs with >=1 recall call "
          f"{sum(r['recall_calls'] > 0 for r in rows)}/{n}; correct where memory was not passively visible "
          f"{sum(r['correct'] for r in hidden)}/{len(hidden)}")
    if any("status" in r for r in rows):
        print(f"skill calls in {sum(r.get('skill_calls', 0) > 0 for r in rows)}/{n} runs; "
              f"statuses {sorted((s, sum(r.get('status') == s for r in rows)) for s in {r.get('status') for r in rows})}")
    mean = lambda k: sum(r[k] or 0 for r in rows) / n
    print(f"mean per run: input {mean('input_tokens'):.0f}, cache read {mean('cache_read_tokens'):.0f}, "
          f"cache creation {mean('cache_creation_tokens'):.0f}, output {mean('output_tokens'):.0f}, "
          f"cost ${mean('cost_usd'):.4f}")


if __name__ == "__main__":
    main()
