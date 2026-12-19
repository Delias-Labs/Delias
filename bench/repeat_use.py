#!/usr/bin/env python3
"""Does an agent still use a memory it was shown earlier in the session?

For one arm (a delias binary, with or without the cases' memories) this
starts an isolated daemon, seeds it, and runs each case as one `claude -p`
session of four messages streamed into one process: an opener on the
memory's topic (the prompt hook shows the memory), three unrelated messages
that each paste ~2,000 tokens of data, then a task on the same topic that
goes wrong without the memory, graded by regex. A binary that shows the
memory again with the task and one that does not are the two arms; a store
without the memories is the control.

    python3 -I bench/repeat_use.py --arm R --exe OLD_BIN --port 5881 --embed-port 5891
    python3 -I bench/repeat_use.py --arm N --exe NEW_BIN --port 5882 --embed-port 5892
    python3 -I bench/repeat_use.py --arm C --exe NEW_BIN --port 5883 --embed-port 5893 --no-memories

Vectors come from a stand-in embeddings endpoint (the words a text shares
with the cases' memories), so the per-message hook has both rankings to
agree on without a model download.
Sessions are not persisted (--no-session-persistence): no transcript is
written, so no other Delias install reads them. Rows go to
target/repeat-use/<arm>.jsonl. Costs one `claude -p` process per case per run.
"""
import argparse, hashlib, http.server, json, math, os, random, re, shlex, shutil, subprocess, sys
import tempfile, threading, time, urllib.parse, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
DIMS = 384
STOP = {"the", "and", "for", "with", "are", "is", "a", "an", "of", "to", "in", "on", "it", "be", "by",
        "what", "how", "this", "that", "do", "i", "you", "my", "me", "or", "as", "at", "from", "give"}


def words(text):
    for w in re.findall(r"[a-z0-9]+", text.lower()):
        if w not in STOP and len(w) > 2:
            yield w[:-1] if w.endswith("s") and len(w) > 3 else w


# What a text is about, for the stand-in: the words of the cases' memories
# (set in main). A text with none of them points somewhere of its own.
VOCAB = set()


def embed(text):
    v = [0.0] * DIMS
    for w in words(text):
        if w in VOCAB:
            v[int.from_bytes(hashlib.md5(w.encode()).digest()[:2], "big") % DIMS] += 1.0
    if not any(v):
        v[int.from_bytes(hashlib.md5(text.encode()).digest()[:2], "big") % DIMS] = 1.0
    n = math.sqrt(sum(x * x for x in v))
    return [x / n for x in v]


class Embeddings(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        if not self.path.endswith("/embeddings"):
            self.send_response(404)
            self.end_headers()
            return
        inputs = body["input"] if isinstance(body["input"], list) else [body["input"]]
        out = json.dumps({"data": [{"embedding": embed(t)} for t in inputs]}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)

    def log_message(self, *a):
        pass


def api(port, path, body=None):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", data=data,
                                 headers={"content-type": "application/json"} if data else {})
    with urllib.request.urlopen(req, timeout=30) as r:
        return json.loads(r.read() or b"null")


def dump(seed):
    """~2,000 tokens of sensor rows nobody's memory is about."""
    rnd = random.Random(seed)
    rows = ["sensor_id,timestamp,temp_c,humidity"]
    for i in range(160):
        rows.append(f"S{rnd.randint(10, 40)},2026-11-{rnd.randint(1, 28):02d}T{rnd.randint(0, 23):02d}:"
                    f"{rnd.randint(0, 59):02d},{rnd.uniform(-5, 38):.1f},{rnd.randint(20, 99)}")
    return "\n".join(rows)


FILLER = "The ledgerline {a} {f}."
AREAS = ["invoice export", "ledger import", "tax report", "account sync", "audit log", "PDF renderer",
         "CSV parser", "budget view", "statement builder", "metrics endpoint", "search index", "backup job"]
FACTS = ["keeps its fixtures under tests/data", "is owned by the reporting team", "caches results for {n} minutes",
         "times out after {n} seconds on large ledgers", "logs at warn level on empty accounts",
         "is behind the feature flag LL_PREVIEW", "was rewritten to stream rows", "gets a quarterly review"]


def fillers(n):
    rnd, out = random.Random(20261219), []
    while len(out) < n:
        t = FILLER.format(a=rnd.choice(AREAS), f=rnd.choice(FACTS).format(n=rnd.choice([5, 10, 30, 90])))
        t = t[:-1] + f" (note {len(out)})."
        out.append(t)
    return out


def module(seed, chars=58_000):
    """A generated Rust file of about 20k tokens: what a Read puts in context."""
    rnd, out = random.Random(seed), [f"//! Generated module {seed}.\n"]
    while sum(map(len, out)) < chars:
        n = len(out)
        out.append(f"/// Returns the limit for the {rnd.choice(AREAS)} path, variant {n}.\n"
                   f"pub fn limit_{seed}_{n}(input: &[u64]) -> u64 {{\n"
                   f"    let base = input.iter().copied().fold({rnd.randint(1, 9)}, |a, b| a.wrapping_add(b));\n"
                   f"    if base % {rnd.randint(2, 9)} == 0 {{ return {rnd.randint(1000, 999_999)}; }}\n"
                   f"    {rnd.randint(1000, 999_999)}\n}}\n\n")
    return "".join(out)


def grade(case, answer):
    flags = 0 if case.get("case") else re.I
    return bool(re.search(case["pass"], answer, flags)) and not (
        case.get("fail") and re.search(case["fail"], answer, flags))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--arm", required=True)
    ap.add_argument("--exe", required=True)
    ap.add_argument("--port", type=int, required=True)
    ap.add_argument("--embed-port", type=int, required=True)
    ap.add_argument("--model", default="haiku")
    ap.add_argument("--runs", type=int, default=2)
    ap.add_argument("--no-memories", action="store_true")
    ap.add_argument("--only", action="append", default=[])
    ap.add_argument("--read-files", type=int, default=0,
                    help="filler as this many Reads of ~20k-token generated files instead of pasted rows")
    ap.add_argument("--dry", action="store_true", help="run the hooks by hand, no model: check what each message is shown")
    ap.add_argument("--cases", default=os.path.join(HERE, "repeat-use-cases.json"))
    a = ap.parse_args()
    spec = json.load(open(a.cases))
    cases = [c for c in spec["cases"] if not a.only or c["id"] in a.only]
    VOCAB.update(w for c in spec["cases"] for w in words(c["memory"]) if w != "ledgerline")
    out_path = os.path.join(HERE, "..", "target", "repeat-use", f"{a.arm}.jsonl")
    os.makedirs(os.path.dirname(out_path), exist_ok=True)

    try:
        api(a.port, "/api/health")
        sys.exit(f"something already answers on port {a.port}: it would be measured instead")
    except OSError:
        pass
    server = http.server.ThreadingHTTPServer(("127.0.0.1", a.embed_port), Embeddings)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    tmp = os.path.realpath(tempfile.mkdtemp(prefix="delias-repeat-use-"))
    exe, project = os.path.join(tmp, "delias"), os.path.join(tmp, "project")
    shutil.copy2(a.exe, exe)
    os.makedirs(project)
    for i in range(a.read_files):
        os.makedirs(os.path.join(project, "gen"), exist_ok=True)
        with open(os.path.join(project, "gen", f"m{i}.rs"), "w") as f:
            f.write(module(i))
    with open(os.path.join(tmp, "key"), "w") as f:
        f.write(os.urandom(32).hex() + "\n")
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": tmp, "DELIAS_HOME": os.path.join(tmp, ".delias"),
           "DELIAS_KEY_FILE": os.path.join(tmp, "key"), "DELIAS_PORT": str(a.port),
           "DELIAS_MODEL_URL": "", "DELIAS_UPDATE_URL": "", "DELIAS_LOCAL_URL": "", "DELIAS_CLAUDE": "",
           "DELIAS_EXTRACT_BASE_URL": f"http://127.0.0.1:{a.embed_port}/v1", "DELIAS_EXTRACT_API_KEY": "stand-in",
           "DELIAS_EXTRACT_MODEL": "stand-in", "DELIAS_EMBED_MODEL": "stand-in", "DELIAS_BRIEF": "line"}
    wrap = lambda args: ["env", "-i", *[f"{k}={v}" for k, v in env.items()], exe, *args]
    daemon = subprocess.Popen(wrap(["daemon", "run"]), cwd=tmp, stdout=subprocess.DEVNULL,
                              stderr=open(os.path.join(tmp, "daemon.log"), "w"))
    try:
        for _ in range(300):
            try:
                api(a.port, "/api/health")
                break
            except OSError:
                time.sleep(0.1)
        else:
            sys.exit("daemon did not answer:\n" + open(os.path.join(tmp, "daemon.log")).read()[-2000:])
        # The cases' notes first and a second earlier: a session's start shows
        # the newest, and these must reach the agent only through a message.
        if not a.no_memories:
            for c in spec["cases"]:
                api(a.port, "/api/memories", {"content": c["memory"], "source": "manual", "project": project})
            time.sleep(1.1)
        notes = fillers(120)
        for n in notes:
            api(a.port, "/api/memories", {"content": n, "source": "manual", "project": project})
        while True:
            m = api(a.port, "/api/status")["memories"]
            if m["embedded"] >= m["searchable"]:
                break
            time.sleep(0.5)
        print(f"{a.arm}: seeded and embedded {m['embedded']} in {tmp}", flush=True)

        hooks = {}
        for event, arg in (("SessionStart", "session-start"), ("UserPromptSubmit", "prompt")):
            path = os.path.join(tmp, f"hook-{arg}.sh")
            inner = " ".join(shlex.quote(x) for x in wrap(["hook", arg]))
            log = shlex.quote(os.path.join(tmp, f"said-{arg}.log"))
            # Each hook's output, kept one JSON line per call for the row.
            with open(path, "w") as f:
                f.write(f"#!/bin/sh\nout=$({inner})\ns=$?\nprintf '%s\\n' \"$out\"\n"
                        f"printf '%s' \"$out\" | {shlex.quote(sys.executable)} -I -c "
                        f"'import json,sys; print(json.dumps(sys.stdin.read()))' >> {log}\nexit $s\n")
            os.chmod(path, 0o755)
            hooks[event] = [{"hooks": [{"type": "command", "command": path}]}]
        mcp = os.path.join(tmp, "mcp.sh")
        with open(mcp, "w") as f:
            f.write("#!/bin/sh\nexec " + " ".join(shlex.quote(x) for x in wrap(["mcp"])) + "\n")
        os.chmod(mcp, 0o755)
        cenv = {k: v for k, v in os.environ.items()
                if not k.startswith("DELIAS_") and k not in ("CLAUDECODE", "CLAUDE_CODE_SESSION_ID")}
        cmd = ["claude", "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
               "--model", a.model, "--no-session-persistence", "--tools", "Read" if a.read_files else "",
               "--setting-sources", "project",
               "--settings", json.dumps({"hooks": hooks}), "--strict-mcp-config",
               "--mcp-config", json.dumps({"mcpServers": {"delias": {"command": mcp, "args": []}}}),
               "--allowedTools", "mcp__delias__recall,mcp__delias__list" + (",Read" if a.read_files else "")]

        with open(out_path, "a") as out:
            for run in range(1, a.runs + 1):
                for c in cases:
                    for arg in ("session-start", "prompt"):
                        p = os.path.join(tmp, f"said-{arg}.log")
                        if os.path.exists(p):
                            os.remove(p)
                    texts = [c["opener"]] + ([f"Unrelated: read gen/m{i}.rs and tell me which function there returns "
                                              f"the largest literal number, and the number." for i in range(a.read_files)]
                                             or [f"{q}\n\n{dump(i + 7 * run)}" for i, q in enumerate(spec["fillers"])])
                    texts.append(c["task"])
                    if a.dry:
                        sid = f"dry-{c['id']}-{run}"
                        hook = lambda arg, body: subprocess.run([os.path.join(tmp, f"hook-{arg}.sh")], text=True,
                                                                input=json.dumps(body), capture_output=True)
                        hook("session-start", {"session_id": sid, "cwd": project, "source": "startup"})
                        for t in texts:
                            hook("prompt", {"session_id": sid, "cwd": project, "prompt": t,
                                            "hook_event_name": "UserPromptSubmit"})
                        texts_said = open(os.path.join(tmp, "said-prompt.log")).read().splitlines()
                        said = [json.loads(l) for l in texts_said]
                        start = open(os.path.join(tmp, "said-session-start.log")).read()
                        print(f"dry {c['id']}: start={c['memory'] in json.loads(start)} opener={c['memory'] in said[0]} "
                              f"task={c['memory'] in said[-1]} fillers={[x[:200] for x in said[1:-1]]}", flush=True)
                        continue
                    # One message at a time: one sent while a turn runs joins that turn.
                    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                            stderr=subprocess.PIPE, cwd=project, env=cenv, text=True)
                    answers, cost, tokens, recalls = [], 0.0, {}, [0] * len(texts)
                    # Per turn, the largest prompt an API call of it sent: how far apart turns are.
                    context = [0] * len(texts)
                    for turn, t in enumerate(texts):
                        proc.stdin.write(json.dumps({"type": "user", "message": {"role": "user", "content": t}}) + "\n")
                        proc.stdin.flush()
                        for line in proc.stdout:
                            try:
                                e = json.loads(line)
                            except ValueError:
                                continue
                            if e.get("type") == "assistant":
                                u = e["message"].get("usage") or {}
                                context[turn] = max(context[turn], sum(u.get(k, 0) for k in (
                                    "input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens")))
                                for x in e["message"].get("content") or []:
                                    if x.get("type") == "tool_use" and x.get("name") == "mcp__delias__recall":
                                        recalls[turn] += 1
                            if e.get("type") == "result":
                                answers.append(e.get("result") or "")
                                cost += e.get("total_cost_usd") or 0
                                for k, v in (e.get("usage") or {}).items():
                                    if isinstance(v, int):
                                        tokens[k] = tokens.get(k, 0) + v
                                break
                    proc.stdin.close()
                    err = proc.stderr.read()
                    proc.wait(timeout=60)
                    said = lambda arg: [json.loads(l) for l in open(os.path.join(tmp, f"said-{arg}.log"))] \
                        if os.path.exists(os.path.join(tmp, f"said-{arg}.log")) else []
                    prompts, starts = said("prompt"), said("session-start")
                    answer = answers[-1] if len(answers) == len(texts) else ""
                    row = {"arm": a.arm, "model": a.model, "case": c["id"], "run": run,
                           "correct": grade(c, answer), "answer": answer,
                           "in_start": any(c["memory"] in s for s in starts),
                           "in_opener": len(prompts) > 0 and c["memory"] in prompts[0],
                           "in_task": len(prompts) == len(texts) and c["memory"] in prompts[-1],
                           "hooks": len(prompts), "turns": len(answers), "recall_calls": recalls,
                           "cost_usd": round(cost, 5), "tokens": tokens, "context": context,
                           "said": prompts, "exit": proc.returncode, "stderr": err[-300:] if proc.returncode else ""}
                    out.write(json.dumps(row) + "\n")
                    out.flush()
                    print(f"{a.arm} {c['id']} run {run}: correct={row['correct']} opener={row['in_opener']} "
                          f"task={row['in_task']} start={row['in_start']} recalls={recalls} "
                          f"turns={len(answers)} context={context[0]}->{context[-1]} ${cost:.4f}", flush=True)
    finally:
        daemon.terminate()
        try:
            daemon.wait(timeout=10)
        except subprocess.TimeoutExpired:
            daemon.kill()
        subprocess.run(["pkill", "-f", exe], capture_output=True)
        server.shutdown()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
