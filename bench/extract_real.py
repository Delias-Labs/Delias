#!/usr/bin/env python3
"""The extraction arm of the real-session comparison.

The same stretch of the same session, read by the product's own extraction —
batches, reconcile, supersede, the gray-zone question — with `claude -p`
behind bench/claude_shim.py doing the reading, so both arms use the same
model and differ only in route: the agent saving as it works, or a separate
pass over the transcript.

  BENCH_E5_DIR=... python3 bench/extract_real.py --transcript <file> \\
      --from <byte> --to <byte> --home <dir>
"""
import argparse, json, os, shutil, signal, subprocess, time
import agent_real, answer_real, locomo

HERE = os.path.dirname(os.path.abspath(__file__))
DELIAS = os.path.join(HERE, "..", "target", "release", "delias")


def wait_for_extraction(deadline):
    while True:
        # The counts, not a page of the jobs table: a long stretch has more
        # batches than one listing returns.
        status = locomo.api("/api/status")
        queued, parked = status["jobs"]["queued"], status["jobs"]["error"]
        running = locomo.api("/api/jobs?status=running")["jobs"]
        print(f"    {queued + len(running)} batches left, {parked} parked, "
              f"{status['memories']['total']} memories", flush=True)
        if not queued and not running:
            # A parked batch is a hole in this arm's memory, not a result.
            if parked:
                raise RuntimeError(f"{parked} batches parked; see the daemon log")
            return status
        if time.time() > deadline:
            raise TimeoutError("extraction did not finish")
        time.sleep(20)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--transcript", required=True)
    ap.add_argument("--from", dest="start", type=int, required=True)
    ap.add_argument("--to", dest="end", type=int, required=True)
    ap.add_argument("--home", required=True)
    ap.add_argument("--port", default="5763")
    ap.add_argument("--shim-port", default="5762")
    ap.add_argument("--questions", default=os.path.join(HERE, "real-questions.json"))
    ap.add_argument("--answer-only", action="store_true",
                    help="the store is already built: only answer the questions")
    ap.add_argument("--extract-prompt",
                    help="a file to read the extraction prompt from, in place of the product's")
    args = ap.parse_args()
    if args.end <= args.start:
        raise SystemExit("--to must be past --from")

    home = os.path.abspath(args.home)
    if not args.answer_only and os.path.exists(os.path.join(home, ".delias", "delias.db")):
        raise SystemExit(f"{home} already holds a store: use a fresh --home, "
                         "or --answer-only to answer from this one")
    proj = os.path.join(home, "delias-replay")
    os.makedirs(proj, exist_ok=True)
    tdir = os.path.join(home, ".claude", "projects", "-delias-replay")
    os.makedirs(tdir, exist_ok=True)
    tpath = os.path.join(tdir, "session.jsonl")
    with open(args.transcript, "rb") as f:
        f.seek(max(args.start - 1, 0))
        raw = f.read(args.end - args.start + (1 if args.start else 0))

    # The key in the scratch home, not the login Keychain on macOS.
    env = dict(os.environ, HOME=home, DELIAS_HOME=os.path.join(home, ".delias"),
               DELIAS_PORT=args.port, DELIAS_KEY_FILE=os.path.join(home, "key"),
               DELIAS_EXTRACT_BASE_URL=f"http://127.0.0.1:{args.shim_port}/v1",
               DELIAS_EXTRACT_API_KEY="shim", DELIAS_EXTRACT_MODEL="claude-p")
    # The user's own agent folders, which the yes to history would read too.
    for name in ("CLAUDE_CONFIG_DIR", "CODEX_HOME"):
        env.pop(name, None)
    # The product's own prompt and the local embedder, whatever the shell was
    # set up for: an inherited override would change the arm under test. The
    # prompt is swapped only when this run is the one measuring the wording.
    for k in ("DELIAS_EXTRACT_PROMPT", "DELIAS_EMBED_MODEL", "DELIAS_EMBED_DIMS",
              "DELIAS_LOCAL_EMBED_MODEL"):
        env.pop(k, None)
    if args.extract_prompt and args.answer_only:
        # Nothing extracts on this run, so the store was built with whatever
        # prompt built it — printing this one would record the arm wrongly.
        raise SystemExit("--extract-prompt does nothing with --answer-only")
    if args.extract_prompt:
        with open(args.extract_prompt) as f:
            prompt = f.read()
        # Blank, the daemon falls back to the product's own prompt and the
        # run would be recorded against the wrong arm.
        if not prompt.strip():
            raise SystemExit(f"{args.extract_prompt} is empty")
        env["DELIAS_EXTRACT_PROMPT"] = prompt
        print(f"extracting with the prompt in {args.extract_prompt}", flush=True)
    if not args.answer_only:
        # Already in place when only answering, and the variable need not be.
        os.makedirs(os.path.join(home, ".delias", "models"), exist_ok=True)
        e5 = os.environ["BENCH_E5_DIR"]
        # Lower case: `model_dir` looks the name up that way, and a capital
        # would have the daemon download the model again.
        dst = os.path.join(home, ".delias", "models", os.path.basename(e5).lower())
        if not os.path.exists(dst):
            shutil.copytree(e5, dst)

    shim_log = open(os.path.join(home, "shim.log"), "w")
    shim = subprocess.Popen(
        ["python3", os.path.join(HERE, "claude_shim.py"), "--port", args.shim_port,
         "--cwd", proj, "--model", agent_real.CLI_MODEL],
        stderr=shim_log,
        # Its own group: stopping it must take the `claude -p` it started with
        # it, or that keeps running on the subscription after the run reports.
        start_new_session=True)
    # From here on the shim and the daemon are stopped whatever happens.
    try:
        agent_real.refuse_project_memory(proj)
        subprocess.run([DELIAS, "daemon", "start"], env=env, check=True)
        # As in the other arm: a daemon already on the port is not ours, and
        # would answer for a store this run never built.
        if not os.path.exists(os.path.join(home, ".delias", "delias.db")):
            raise SystemExit(f"another daemon holds port {args.port}: stop it, or pass --port")
        locomo.DELIAS = f"http://127.0.0.1:{args.port}"
        if not args.answer_only:
            # What was said before this store was made is history, which is
            # read only after a yes.
            locomo.api("/api/history", {"distil": True})
            # Whole entries only, as the other arm writes them.
            raw = agent_real.whole_lines(raw, args.start)
            with open(tpath, "wb") as f:
                f.write(raw)
            turns = [t for t in (agent_real.turn(line) for line in raw.split(b"\n") if line) if t]
            print(f"{len(turns)} turns", flush=True)
            queued = locomo.api("/api/ingest", {"path": tpath})["entries"]
            # Zero can also mean the watcher got there first, so the queue is
            # what settles it: nothing at all means the range held nothing
            # salient, and an empty store answered would read as extraction
            # losing what it never saw.
            if not queued:
                status = locomo.api("/api/status")
                queued = (status["jobs"]["queued"]
                          + len(locomo.api("/api/jobs?status=running")["jobs"])
                          + status["memories"]["total"])
            if not queued:
                raise RuntimeError("the stretch queued no batches: check --from/--to")
            print(f"    queued {queued} entries", flush=True)
            # Generous: every batch the shim cannot answer inside the daemon's
            # own wait costs a five-minute deferral before its retry is served.
            wait_for_extraction(time.time() + 4 * 3600)
        locomo.wait_for_vectors(time.time(), 900, locomo.api("/api/status"))
        print(f"extracted {locomo.api('/api/status')['memories']['total']} memories", flush=True)

        # Extraction stores a memory under the project the transcript names,
        # not under the replay directory.
        # Written when the store was built, so answering it later names the
        # project this arm extracted rather than whatever daemon replies.
        marker = os.path.join(home, "project.txt")
        if not args.answer_only:
            projects = locomo.api("/api/status")["projects"]
            if len(projects) != 1:
                raise RuntimeError(f"expected one project in the store, found {projects}")
            open(marker, "w").write(projects[0])
        project = open(marker).read().strip()
        agent_real.require_store(project)
        projects = [project]
        print(f"answering against {projects[0]}", flush=True)
        questions = json.load(open(args.questions))
        answer_real.report(questions, answer_real.ask(questions, projects[0], proj),
                           os.path.join(home, "results.json"))
    finally:
        # Left running, they would serve the next run's questions.
        subprocess.run([DELIAS, "daemon", "stop"], env=env)
        if shim.poll() is None:
            # Its whole group: the `claude -p` it started outlives it
            # otherwise, spending the subscription after the run has reported.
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
