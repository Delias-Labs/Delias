#!/usr/bin/env python3
"""The table in docs/performance.md, measured.

Builds a store of 50,000 memories in a scratch home, starts a daemon on it
with the local embedder, and times what the table lists: binary size, idle
memory, cold start, recall by keyword and by meaning, an MCP tool call over
stdio; and also the two hooks that run on every user message and every tool call.

    python3 bench/budgets.py [--memories 50000] [--embed-model-dir ~/.delias/models] [--scopes]

--scopes measures the store as a team install would hold it: a tenth of it on
the global shelf, every row labelled with one of five scopes (on a binary that
has the column), a tenth of the project rows shadowing a global one (on a
binary that has links), and recall timed once more with a view naming three
of the scopes.
--mode work also labels a fifth of the rows `work:me` and asks every recall,
hook and MCP call as a work session would (`X-Delias-Mode: work`, and
DELIAS_MODE=work for the processes), so a work session's narrower view is
what is timed.
An older binary ignores the labels and the view, which is what makes it the
baseline: the same store and the same queries, without the work scopes add.

Costs no tokens. Embedding 50,000 memories locally is the slow part.

The store's key is kept in a file in the scratch home (DELIAS_KEY_FILE), never
in the login Keychain. Known limit: --scopes and --rewrite-text edit the store
with Python's SQLite, which cannot open an encrypted store, so they work only
with a binary from before the store was encrypted.
"""
import argparse, json, os, random, shutil, statistics, subprocess, sys, tempfile, time, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
# DELIAS_BENCH_EXE measures another build, e.g. an older commit against the same store.
EXE = os.environ.get("DELIAS_BENCH_EXE") or os.path.join(HERE, "..", "target", "release", "delias")
# Words as they fall in real text: a few very common, most rare (Zipf). A
# small vocabulary made every two-word query match a third of the store,
# which timed the ranking of seventeen thousand rows rather than a recall.
_DICT = [w.strip().lower() for w in open("/usr/share/dict/words") if w.strip().isalpha()]
_ZIPF = random.Random(1)
VOCAB = _ZIPF.sample(_DICT, 20_000)
WEIGHTS = [1 / (r + 1) for r in range(len(VOCAB))]


def words(rnd, k):
    return rnd.choices(VOCAB, weights=WEIGHTS, k=k)


def sentence(rnd):
    return " ".join(words(rnd, rnd.randint(10, 22))).capitalize() + "."


def fixture(n, path, scopes=False):
    rnd = random.Random(20260928)
    projects = [f"/work/project-{i:02d}" for i in range(20)] + [None]
    # With scopes, a tenth global: what makes the shadowing check do work.
    shelf = (lambda: None if rnd.random() < 0.1 else rnd.choice(projects[:-1])) if scopes \
        else (lambda: rnd.choice(projects))
    mems = []
    t = int(time.time()) - 365 * 86400
    for i in range(n):
        ts = t + i * (365 * 86400 // n)
        mems.append({
            "id": f"00000000-0000-7000-8000-{i:012d}",
            "type": rnd.choice(["semantic", "semantic", "procedural", "episodic"]),
            "content": sentence(rnd),
            "subject": " ".join(words(rnd, 2)),
            "project": shelf(),
            "agent": "", "session_id": None, "source": "import", "source_ref": None,
            "confidence": 0.9, "status": "active", "superseded_by": None, "version": 1,
            "event_at": None, "created_at": ts, "updated_at": ts, "said_at": ts,
            "embedded": 0, "corroborations": 0,
        })
    json.dump({"@context": {"@vocab": "https://delias.dev/vocab#", "memories": {"@container": "@list"}},
               "@type": "Export", "version": 1, "exported_at": int(time.time()), "memories": mems},
              open(path, "w"))


MODE = None


def get(url, port):
    t = time.perf_counter()
    req = urllib.request.Request(f"http://127.0.0.1:{port}{url}",
                                 headers={"X-Delias-Mode": MODE} if MODE else {})
    with urllib.request.urlopen(req, timeout=30) as r:
        body = r.read()
    return time.perf_counter() - t, json.loads(body)


def pct(xs, p):
    xs = sorted(xs)
    return xs[min(len(xs) - 1, int(len(xs) * p))] * 1000


def rss_mb(pid):
    out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True).stdout
    return int(out.strip() or 0) / 1024


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--memories", type=int, default=50_000)
    ap.add_argument("--embed-model-dir", default=os.path.expanduser("~/.delias/models"))
    ap.add_argument("--port", default="5897")
    ap.add_argument("--rewrite-text", action="store_true",
                    help="with --home: give the kept rows the current fixture's text")
    ap.add_argument("--scopes", action="store_true",
                    help="a tenth global, five scope labels, and recall timed with a view too")
    ap.add_argument("--mode", choices=["work"],
                    help="with --scopes: a fifth of the rows work:me, and every call as a work session")
    ap.add_argument("--home", help="keep the store here and reuse it on the next run, "
                    "so its vectors are computed once rather than every time")
    a = ap.parse_args()
    if a.mode and not a.scopes:
        sys.exit("--mode needs --scopes")
    try:
        get("/api/health", a.port)
        sys.exit(f"something already answers on port {a.port}: it would be measured instead of this store")
    except OSError:
        pass
    home = os.path.abspath(a.home) if a.home else tempfile.mkdtemp(prefix="delias-budgets-")
    reuse = os.path.exists(os.path.join(home, ".delias", "delias.db"))
    env = dict(os.environ, HOME=home, DELIAS_HOME=os.path.join(home, ".delias"), DELIAS_PORT=a.port,
               DELIAS_LOG="debug", DELIAS_UPDATE_URL="", DELIAS_CLAUDE="",
               # The store's key in a file beside it, never in the login Keychain.
               DELIAS_KEY_FILE=os.path.join(home, "key"))
    for k in list(env):
        if k.endswith("_API_KEY") or k.startswith("DELIAS_EXTRACT") or k in ("DELIAS_MODE", "CLAUDE_CODE_SESSION_ID"):
            env.pop(k)
    os.makedirs(env["DELIAS_HOME"], exist_ok=True)
    if not reuse and os.path.isdir(a.embed_model_dir):
        shutil.copytree(a.embed_model_dir, os.path.join(env["DELIAS_HOME"], "models"))
    # Run a copy from the scratch home: macOS checks access to ~/Documents on
    # every launch from there, which added ~50 ms to each start and each hook
    # — a cost of where this checkout lives, not of the binary a user installs.
    global EXE
    shutil.copy2(EXE, os.path.join(home, "delias"))
    EXE = os.path.join(home, "delias")
    run = lambda *args, **kw: subprocess.run([EXE, *args], env=env, capture_output=True, text=True, **kw)

    print(f"binary            {os.path.getsize(EXE) / 2**20:.1f} MiB", flush=True)
    if reuse and a.rewrite_text:
        # New text for the same rows: vector search costs the same whatever
        # text the vectors stand for, so the slow embedding pass is skipped.
        import sqlite3
        db = sqlite3.connect(os.path.join(env["DELIAS_HOME"], "delias.db"))
        rnd = random.Random(20260928)
        rows = [r[0] for r in db.execute("SELECT rowid FROM memories ORDER BY rowid")]
        db.executemany("UPDATE memories SET content=?, subject=? WHERE rowid=?",
                       [(sentence(rnd), " ".join(words(rnd, 2)), r) for r in rows])
        db.execute("INSERT INTO memories_fts(memories_fts) VALUES('rebuild')")
        db.commit(); db.close()
        print(f"rewrote text      {len(rows)} rows, index rebuilt", flush=True)
    elif reuse:
        print(f"reusing           {home}", flush=True)
    else:
        fx = os.path.join(home, "fixture.jsonld")
        fixture(a.memories, fx, a.scopes)
        t = time.time()
        done = run("import", fx)
        if done.returncode != 0:
            sys.exit(f"import failed: {done.stderr.strip()}")
        print(f"import            {a.memories} memories in {time.time() - t:.0f} s", flush=True)

    # Cold start: process launched to first answer on /api/health.
    starts = []
    for _ in range(5):
        t = time.perf_counter()
        d = subprocess.Popen([EXE, "daemon", "run"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        while True:
            try:
                get("/api/health", a.port); break
            except Exception:
                time.sleep(0.002)
        starts.append(time.perf_counter() - t)
        d.terminate(); d.wait()
    print(f"cold start        median {statistics.median(starts) * 1000:.0f} ms", flush=True)

    if a.scopes:
        # After the starts above, so a binary with the column has migrated
        # the store. Five labels by rowid: deterministic, and every row has one.
        import sqlite3
        db = sqlite3.connect(os.path.join(env["DELIAS_HOME"], "delias.db"))
        if "scope" in [r[1] for r in db.execute("PRAGMA table_info(memories)")]:
            n = db.execute("UPDATE memories SET scope = 'team:t' || (rowid % 5)").rowcount
            print(f"scopes            {n} rows labelled with five scopes", flush=True)
            if a.mode == "work":
                n = db.execute("UPDATE memories SET scope = 'work:me' WHERE rowid % 5 = 0").rowcount
                print(f"work              {n} of them relabelled work:me", flush=True)
            if "shadows" in [r[1] for r in db.execute("PRAGMA table_info(memories)")]:
                # Far more links than a real store holds: the check is timed
                # with work to do, each to a global row of the same scope.
                n = db.execute(
                    "UPDATE memories SET shadows = (SELECT g.id FROM memories g "
                    "WHERE g.status = 'active' AND g.project IS NULL AND g.scope = memories.scope "
                    "AND g.rowid < memories.rowid ORDER BY g.rowid DESC LIMIT 1) "
                    "WHERE project IS NOT NULL AND rowid % 10 = 0").rowcount
                print(f"shadows           {n} project rows shadow a global one", flush=True)
        else:
            print("scopes            no scope column: this binary predates them", flush=True)
        db.commit(); db.close()

    # From here on every call is a work session's, where the binary knows modes.
    global MODE
    MODE = a.mode
    if a.mode:
        env["DELIAS_MODE"] = a.mode

    # Run in the foreground, the daemon logs to stderr; kept for the stages.
    daemon_log = os.path.join(home, "daemon.log")
    daemon = subprocess.Popen([EXE, "daemon", "run"], env=env, stdout=subprocess.DEVNULL,
                              stderr=open(daemon_log, "w"))
    try:
        while True:
            try:
                get("/api/health", a.port); break
            except Exception:
                time.sleep(0.05)
        _, st = get("/api/status", a.port)
        if st["memories"]["total"] != a.memories:
            sys.exit(f"the store holds {st['memories']['total']} memories, not {a.memories}: measuring an empty store proves nothing")
        rnd = random.Random(7)
        # Two words, as the per-turn hook often has after stopwords; drawn
        # from the same distribution as the notes.
        queries = [" ".join(words(rnd, 2)) for _ in range(200)]
        proj = "/work/project-03"

        search = lambda q, extra="": get(f"/api/search?q={urllib.parse.quote(q)}&project={urllib.parse.quote(proj)}&limit=30{extra}", a.port)[0]

        # While the embedder works through the whole store — what someone who
        # just installed the local model, or said yes to history, lives with.
        busy = [search(q) for q in queries[:50]]
        print(f"recall while embedding  p95 {pct(busy, .95):.1f} ms", flush=True)

        t = time.time()
        while True:
            _, st = get("/api/status", a.port)
            done = st["memories"].get("embedded", a.memories)
            if done >= a.memories:
                break
            if time.time() - t > 3600:
                sys.exit(f"gave up embedding at {done}/{a.memories}")
            time.sleep(15)
        print(f"embedding         {a.memories} in {time.time() - t:.0f} s (after the busy pass)", flush=True)

        # Steady state from here: every vector present, the worker loaded.
        for q in queries[:10]:
            search(q)
        mean = [search(q) for q in queries]
        print(f"recall            p95 {pct(mean, .95):.1f} ms (keyword + meaning)", flush=True)
        if a.scopes:
            view = "&view=" + urllib.parse.quote("team:t0,team:t1,team:t2")
            for q in queries[:10]:
                search(q, view)
            viewed = [search(q, view) for q in queries]
            print(f"recall with view  p95 {pct(viewed, .95):.1f} ms (three of five scopes)", flush=True)

        # The two hooks on the hot path, cold processes as the agent runs them.
        tpath = os.path.join(home, ".claude", "projects", "-work-project-03", "s.jsonl")
        os.makedirs(os.path.dirname(tpath), exist_ok=True)
        open(tpath, "w").write(json.dumps({"type": "user", "uuid": "u1", "sessionId": "s", "cwd": proj,
                                           "timestamp": "2026-09-28T00:00:00Z", "message": {"role": "user", "content": "hello"}}) + "\n")
        for hook, payload in (("tool-done", {"session_id": "s", "transcript_path": tpath, "hook_event_name": "PostToolUse", "tool_name": "Bash"}),
                              ("prompt", {"session_id": "s", "transcript_path": tpath, "cwd": proj, "hook_event_name": "UserPromptSubmit", "prompt": "how do we deploy the pipeline"})):
            xs = []
            for _ in range(30):
                t = time.perf_counter()
                subprocess.run([EXE, "hook", hook], env=env, input=json.dumps(payload), capture_output=True, text=True)
                xs.append(time.perf_counter() - t)
            print(f"hook {hook:<12} p95 {pct(xs, .95):.1f} ms (process + daemon)", flush=True)
        t = time.perf_counter(); subprocess.run([EXE, "--version"], env=env, capture_output=True); print(f"process spawn     {(time.perf_counter() - t) * 1000:.1f} ms (delias --version)", flush=True)

        # MCP over stdio, framing included.
        shim = subprocess.Popen([EXE, "mcp"], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL, text=True, cwd=home)
        say = lambda m: (shim.stdin.write(json.dumps(m) + "\n"), shim.stdin.flush())
        say({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "b", "version": "0"}}})
        shim.stdout.readline()
        say({"jsonrpc": "2.0", "method": "notifications/initialized"})
        mcp = []
        for i, q in enumerate(queries[:100]):
            t = time.perf_counter()
            say({"jsonrpc": "2.0", "id": i + 1, "method": "tools/call", "params": {"name": "recall", "arguments": {"query": q, "project": proj}}})
            shim.stdout.readline()
            mcp.append(time.perf_counter() - t)
        shim.terminate()
        print(f"mcp recall        p95 {pct(mcp, .95):.1f} ms", flush=True)
        print(f"daemon RSS        {rss_mb(daemon.pid):.1f} MB (the daemon process; the embedder is a child of its own)", flush=True)

        # Where a search's time goes, from the daemon's own debug line.
        import re
        stages = {"keyword": [], "vector at": [], "total": []}
        unit = {"ns": 1e-6, "µs": 1e-3, "us": 1e-3, "ms": 1.0, "s": 1000.0}
        ms = lambda v: float(re.match(r"[\d.]+", v).group()) * unit[re.sub(r"[\d.]+", "", v)]
        for line in open(daemon_log, errors="replace").readlines():
            m = re.search(r"search: keyword (\S+), vector ready at (\S+), total (\S+),", line)
            if m:
                for k, v in zip(stages, m.groups()):
                    stages[k].append(ms(v.rstrip(",")))
        for k, xs in stages.items():
            if xs:
                xs.sort()
                print(f"  {k:<9} median {xs[len(xs)//2]:.1f} ms, p95 {xs[int(len(xs)*.95)]:.1f} ms (n={len(xs)})", flush=True)
    finally:
        daemon.terminate(); daemon.wait()
        if not a.home:
            shutil.rmtree(home, ignore_errors=True)


if __name__ == "__main__":
    import urllib.parse
    main()
