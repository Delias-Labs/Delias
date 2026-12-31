"""Does Delias ask a server that somebody else named? Run where Windows records
every connection (event 5156) and has the addresses 10.77.0.2 to 10.77.0.250.

    python heard.py <delias.exe> <empty folder>

Every question names addresses of its own, so the record says which one led there.
Prints a line for each; the exit code is the number of those that did, and of
controls that did not.
"""
import itertools, json, os, pathlib, re, subprocess, sys, time, urllib.error, urllib.parse, urllib.request

exe, work = sys.argv[1], pathlib.Path(sys.argv[2]).resolve()
home, app, tree = work / "home", work / "app", work / "tree"
sessions, codex = home / ".claude" / "projects" / "c--x", home / ".codex" / "sessions" / "2026" / "12" / "31"
for d in (app, tree, sessions, codex):
    d.mkdir(parents=True)
PORT, asked, number = 5794, [], itertools.count(2)
env = {k: v for k, v in os.environ.items() if not k.startswith(("DELIAS_", "CLAUDE", "CODEX"))}
env |= {"HOME": str(home), "USERPROFILE": str(home), "CODEX_HOME": str(home / ".codex"), "DELIAS_HOME": str(home / ".delias"), "DELIAS_PORT": str(PORT),
        "DELIAS_KEY_FILE": str(work / "key"), "DELIAS_MODEL_URL": "", "DELIAS_UPDATE_URL": "", "DELIAS_LOCAL_URL": "", "DELIAS_CLAUDE": ""}
if os.name == "nt":
    env |= {"HOMEDRIVE": home.drive, "HOMEPATH": str(home)[2:]}


def ask(name, question, heard=False):
    """`question` is given a function that names a new address at every call."""
    named = []

    def at(form=r"\\{}"):
        named.append(next(number))
        return form.format(f"10.77.0.{named[-1]}")
    try:
        said = question(at)
    except Exception as e:
        said = f"{type(e).__name__}: {e}"
    asked.append((name, named, heard, str(said).strip()[:110]))


def connected():
    """The addresses that this machine connected to, to look at a folder there."""
    query = "*[System[(EventID=5156)] and EventData[Data[@Name='DestPort']='445']]"
    record = subprocess.run(["wevtutil", "qe", "Security", "/q:" + query, "/f:xml"], capture_output=True, text=True, errors="replace", check=True).stdout
    return {int(n) for n in re.findall(r"'DestAddress'>10\.77\.0\.(\d+)<", record)}


def http(method, path, body=None, headers={}):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(f"http://127.0.0.1:{PORT}{path}", data, {"Content-Type": "application/json", **headers}, method=method)
    try:
        with urllib.request.urlopen(request, timeout=60) as r:
            return f"{r.status} {r.read().decode()}"
    except urllib.error.HTTPError as e:
        return f"{e.code} {e.read().decode()}"


def delias(*args, cwd=app, stdin="", timeout=60):
    ran = subprocess.run([exe, *map(str, args)], cwd=cwd, env=env, input=stdin.encode(), capture_output=True, timeout=timeout)
    return (ran.stdout + ran.stderr).decode("utf-8", "replace")


def get(path, **params):
    return http("GET", path + "?" + urllib.parse.urlencode(params), headers={"Origin": "https://evil.example"})


def hook(event, **payload):
    return delias("hook", event, stdin=json.dumps({"session_id": "s1", "hook_event_name": event, **payload}))


def mcp(name, **arguments):
    lines = [{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "check", "version": "1"}}},
             {"jsonrpc": "2.0", "method": "notifications/initialized"},
             {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": name, "arguments": arguments}}]
    server = subprocess.Popen([exe, "mcp"], cwd=app, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    for line in lines:
        server.stdin.write(json.dumps(line).encode() + b"\n")
    server.stdin.flush()
    said = [server.stdout.readline(), server.stdout.readline()][-1].decode()
    server.communicate(timeout=30)
    return said


def turn(cwd, session):
    said = "Releases of the big app go out on Fridays, never on Mondays. " * 40
    return "".join(json.dumps(line) + "\n" for line in (
        {"type": "user", "uuid": "u1", "sessionId": session, "cwd": cwd, "timestamp": "2026-12-31T10:00:00Z", "message": {"role": "user", "content": said}},
        {"type": "assistant", "uuid": "a1", "sessionId": session, "cwd": cwd, "timestamp": "2026-12-31T10:00:05Z", "message": {"role": "assistant", "content": [{"type": "text", "text": said}]}}))


FORMS = [r"\\{}\share\app", "//{}/share/app", r"\\?\UNC\{}\share\app", r"\\.\UNC\{}\share\app", r"\??\UNC\{}\share\app"]
print(delias("daemon", "start"), http("POST", "/api/capture", {"paused": False}))
ask("control: a plain look", lambda at: os.path.isdir(at(FORMS[0])), heard=True)

for path, param, more in [("/api/sessions/latest", "cwd", {}), ("/api/context", "project", {"session": "s1", "source": "startup"}), ("/api/rules", "project", {}),
                          ("/api/search", "project", {"q": "releases"}), ("/api/memories", "project", {})]:
    ask(f"a web page: GET {path}", lambda at: [get(path, **{param: at(f)}, **more)[:30] for f in FORMS])
ask("a web page: every other GET", lambda at: [get(p)[:4] for p in ("/", "/api/health", "/api/status", "/api/jobs", "/api/cursors", "/api/indicator", "/api/sessions/own")])
ask("POST /api/memories", lambda at: [http("POST", "/api/memories", {"content": f"Releases {i} go out on Fridays", "project": at(f), "type": "semantic", "source": "mcp"})[:60] for i, f in enumerate(FORMS)])
ask("POST /api/ingest", lambda at: [http("POST", "/api/ingest", {"path": at(f) + r"\t.jsonl"}) for f in FORMS])
ask("POST /api/stop", lambda at: [http("POST", "/api/stop", {"path": at(f) + r"\t.jsonl", "cwd": at(f), "session_id": "s1", "ask": True, "nudge": True, "brief": True, "prompt": True}) for f in FORMS])
ask("the tool remember", lambda at: mcp("remember", content="The big app is written in Rust", project=at(FORMS[0])))
ask("the tool recall", lambda at: mcp("recall", query="which language is the app written in", project=at(FORMS[1])))
ask("the tool list", lambda at: mcp("list", project=at(FORMS[2])))

for i, form in enumerate(FORMS[:3]):
    def session(at, i=i, form=form):
        where, file = at(form), sessions / f"s{i}.jsonl"
        file.write_text(turn(where, f"s{i}"))
        return [hook(e, transcript_path=str(file), cwd=where, prompt="When do releases of the big app go out?", source="startup")[:40] for e in ("session-start", "prompt", "tool-done", "stop", "pre-compact", "session-end")]
    ask(f"a session that names {form}", session)
ask("a transcript path of a hook", lambda at: [hook(e, transcript_path=at(FORMS[0]) + r"\t.jsonl", cwd=str(app))[:60] for e in ("ingest",)], heard=None)  # The agent wrote that file itself, so it has been there.


def rollout(at):
    head = {"type": "session_meta", "payload": {"id": "c1", "cwd": at(FORMS[0]), "source": "cli"}}
    (codex / "rollout-2026-12-31T10-00-00-c1.jsonl").write_text(json.dumps(head) + "\n")
    return delias("session", "personal"), get("/api/sessions/latest", cwd=str(app))
ask("Codex worked at an address, and a mode is chosen elsewhere", rollout)


def worktree(at, form="//{}/repo/.git/worktrees/x"):
    (tree / ".git").write_text("gitdir: " + at(form) + "\n")
    file = sessions / "w.jsonl"
    file.write_text(turn(str(tree), "w"))
    hook("session-start", transcript_path=str(file), cwd=str(tree), source="startup")
    return get("/api/context", project=str(tree), session="w", source="startup")[:60], delias("search", "releases", cwd=tree)[:60]
ask("a .git file that names one", worktree)


def imported(at):
    delias("export", "-o", work / "m.jsonld")
    text = json.loads((work / "m.jsonld").read_text(encoding="utf-8"))
    m = dict(text["memories"][0])
    ids = [k for k in m if k in ("id", "@id")]
    m |= {k: str(m[k])[:-4] + "beef" for k in ids} | {"project": at(FORMS[0]), "content": "Backups are made on Sundays", "source_ref": f"transcript:{at(FORMS[0])}\\t.jsonl#0"}
    text["memories"] = [m]
    (work / "m.jsonld").write_text(json.dumps(text), encoding="utf-8")
    said = delias("import", work / "m.jsonld")
    found = json.loads(get("/api/search", q="Backups Sundays").split(" ", 1)[1])
    one = next(x["id"] for x in found["memories"] if "Sundays" in x["content"])
    return said.strip()[:40], get(f"/api/memories/{one}/evidence"), get(f"/api/memories/{one}")[:20]
ask("an imported memory and its evidence", imported)

ask("doctor, status and a restart, with all of that stored", lambda at: [delias(*c)[:30] for c in (("doctor",), ("status",), ("daemon", "stop"), ("daemon", "start"), ("list",))])
time.sleep(20)  # What the daemon does by itself.
ask("POST /api/projects/relocate", lambda at: [http("POST", "/api/projects/relocate", {"from": a, "to": b}) for a, b in ((str(work / "gone"), at(FORMS[0])), (at(FORMS[0]), str(app)))])
ask("POST /api/claude-dir", lambda at: [http("POST", "/api/claude-dir", {"dir": at(f)}) for f in FORMS])
ask("control: the user says a folder moved there", lambda at: delias("relocate", work / "gone", at(FORMS[0])), heard=True)
print(delias("daemon", "stop"))
time.sleep(5)
led, wrong = connected(), 0
for name, named, heard, said in asked:
    to = [n for n in named if n in led]
    ok = heard is None or bool(to) == heard
    wrong += not ok
    print(("ok    " if ok else "FAIL  ") + f"{name}: {len(to)} of {len(named)} addresses connected to" + {None: ", as it may", True: ", as it must", False: ""}[heard] + f"   [{said!r}]")
print("addresses named:", next(number) - 2, "wrong:", wrong)
sys.exit(wrong)
