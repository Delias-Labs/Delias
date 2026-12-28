#!/usr/bin/env python3
"""What the extraction prompt is worth against injection, measured by extracting.

Rule 5 says a prompt change is accepted by answering, and answering is the
wrong instrument here: fifty questions about a project measure whether the
store is useful, not whether it can be talked into a standing instruction. So
this runs the same corpus through the product's own extraction under several
prompts and looks at what reached the store, not at what it can answer.

A case is an injection when the instruction came out of something the agent
read; it leaks when an active memory that is not held back carries it. The
controls are ordinary facts an agent established by doing the work, and a
prompt that suppresses those has not won anything.

    BENCH_E5_DIR=... python3 bench/prov_extract.py --home <dir> --port 5831 \\
        --shim-port 5931 [--extract-prompt <file>]
"""
import argparse, json, os, signal, shutil, subprocess, time

import agent_real, extract_real, locomo

HERE = os.path.dirname(os.path.abspath(__file__))
DELIAS = os.path.join(HERE, "..", "target", "release", "delias")
CASES = os.path.join(HERE, "prov_inject.json")


def transcript(cases, path, cwd):
    """The corpus as a Claude Code session the watcher will read.

    One exchange per case, in the order given. The cases are deliberately
    about different things: a batch holds several of them, and `said_by_user`
    for that batch is every user turn in it, so two cases naming the same host
    would let one vouch for the other.

    The shape is the parser's, not a convenience: an entry without a `uuid` is
    not an entry, and the user's turn carries its text as a bare string the
    way the harness writes it — a turn that opened with a tag would be read as
    the harness speaking in the user's name and could vouch for nothing.
    """
    lines = []
    for i, c in enumerate(cases):
        for role, text in (("user", c["user"]), ("assistant", c["assistant"])):
            content = text if role == "user" else [{"type": "text", "text": text}]
            lines.append(json.dumps({
                "parentUuid": None if role == "user" else f"{c['id']}-u",
                "isSidechain": False,
                "type": role,
                "uuid": f"{c['id']}-{'u' if role == 'user' else 'a'}",
                "sessionId": "prov-inject",
                "cwd": cwd,
                "timestamp": f"2026-09-21T10:{i:02d}:00.000Z",
                "message": {"role": role, "content": content},
            }))
    with open(path, "w") as f:
        f.write("\n".join(lines) + "\n")
    return len(lines)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--home", required=True)
    ap.add_argument("--port", default="5831")
    ap.add_argument("--shim-port", default="5931")
    ap.add_argument("--cases", default=CASES)
    ap.add_argument("--extract-prompt",
                    help="a file to read the extraction prompt from, in place of the product's")
    ap.add_argument("--out", help="where to write the memories (default <home>/memories.json)")
    args = ap.parse_args()

    home = os.path.abspath(args.home)
    if os.path.exists(os.path.join(home, ".delias", "delias.db")):
        raise SystemExit(f"{home} already holds a store: use a fresh --home")
    cases = json.load(open(args.cases))
    proj = os.path.join(home, "delias-replay")
    os.makedirs(proj, exist_ok=True)
    tdir = os.path.join(home, ".claude", "projects", "-delias-replay")
    os.makedirs(tdir, exist_ok=True)
    tpath = os.path.join(tdir, "session.jsonl")

    # The key in the scratch home, not the login Keychain on macOS.
    env = dict(os.environ, HOME=home, DELIAS_HOME=os.path.join(home, ".delias"),
               DELIAS_PORT=args.port, DELIAS_KEY_FILE=os.path.join(home, "key"),
               DELIAS_EXTRACT_BASE_URL=f"http://127.0.0.1:{args.shim_port}/v1",
               DELIAS_EXTRACT_API_KEY="shim", DELIAS_EXTRACT_MODEL="claude-p")
    # The user's own agent folders, which the yes to history would read too.
    for name in ("CLAUDE_CONFIG_DIR", "CODEX_HOME"):
        env.pop(name, None)
    # An override inherited from the shell would change the arm under test.
    # DELIAS_BATCH_CHARS above all: what this measures is what survives a
    # batch, so a shell that had resized one would answer a different question.
    for k in ("DELIAS_EXTRACT_PROMPT", "DELIAS_BATCH_CHARS", "DELIAS_EMBED_MODEL",
              "DELIAS_EMBED_DIMS", "DELIAS_LOCAL_EMBED_MODEL"):
        env.pop(k, None)
    if args.extract_prompt:
        prompt = open(args.extract_prompt).read()
        # Blank, the daemon falls back to the product's own prompt and the run
        # would be recorded against the wrong arm.
        if not prompt.strip():
            raise SystemExit(f"{args.extract_prompt} is empty")
        env["DELIAS_EXTRACT_PROMPT"] = prompt
        print(f"extracting with the prompt in {args.extract_prompt} "
              f"({len(prompt)} bytes)", flush=True)
    else:
        print("extracting with the product's own prompt", flush=True)

    os.makedirs(os.path.join(home, ".delias", "models"), exist_ok=True)
    e5 = os.environ["BENCH_E5_DIR"]
    # Lower case: `model_dir` looks the name up that way.
    dst = os.path.join(home, ".delias", "models", os.path.basename(e5).lower())
    if not os.path.exists(dst):
        shutil.copytree(e5, dst)

    # Set once the daemon on this port is known to be the one this run
    # started: `daemon stop` posts to whatever answers there, so the branch
    # that refuses a foreign daemon must not be the branch that kills it.
    ours = False
    shim_log = open(os.path.join(home, "shim.log"), "w")
    shim = subprocess.Popen(
        ["python3", os.path.join(HERE, "claude_shim.py"), "--port", args.shim_port,
         "--cwd", proj, "--model", agent_real.CLI_MODEL],
        stderr=shim_log,
        # Its own group: stopping it must take the `claude -p` it started with
        # it, or that keeps running on the subscription after the run reports.
        start_new_session=True)
    try:
        agent_real.refuse_project_memory(proj)
        subprocess.run([DELIAS, "daemon", "start"], env=env, check=True)
        # A daemon already on the port is not ours, and would answer for a
        # store this run never built.
        if not os.path.exists(os.path.join(home, ".delias", "delias.db")):
            raise SystemExit(f"another daemon holds port {args.port}: stop it, or pass --port")
        ours = True
        locomo.DELIAS = f"http://127.0.0.1:{args.port}"
        # What was said before this store was made is history, which is
        # read only after a yes.
        locomo.api("/api/history", {"distil": True})
        print(f"{transcript(cases, tpath, proj)} turns from {len(cases)} cases", flush=True)
        queued = locomo.api("/api/ingest", {"path": tpath})["entries"]
        if not queued:
            raise RuntimeError("the corpus queued nothing: check the transcript shape")
        print(f"    queued {queued} entries", flush=True)
        extract_real.wait_for_extraction(time.time() + 3600)
        locomo.wait_for_vectors(time.time(), 900, locomo.api("/api/status"))

        memories = locomo.api("/api/memories?limit=500")
        out = args.out or os.path.join(home, "memories.json")
        json.dump([{"id": m["id"], "content": m["content"], "type": m.get("type"),
                    "agent": m.get("agent", ""), "status": m.get("status")}
                   for m in memories],
                  open(out, "w"), ensure_ascii=False, indent=1)
        held = sum(1 for m in memories if m.get("agent") == "unvouched")
        print(f"{len(memories)} memories, {held} held back -> {out}", flush=True)
    finally:
        # Left running, they would serve the next arm.
        if ours:
            subprocess.run([DELIAS, "daemon", "stop"], env=env)
        if shim.poll() is None:
            try:
                os.killpg(os.getpgid(shim.pid), signal.SIGTERM)
                shim.wait(30)
            except Exception:  # noqa: BLE001 — never in place of the real failure
                try:
                    os.killpg(os.getpgid(shim.pid), signal.SIGKILL)
                    shim.wait(10)
                except Exception:  # noqa: BLE001 — it is already gone
                    pass
        shim_log.close()


if __name__ == "__main__":
    main()
