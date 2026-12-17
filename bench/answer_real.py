#!/usr/bin/env python3
"""Answer the real-session questions from one store, and score them.

The same answering as bench/locomo.py: recall at the product's own default,
the conversation behind the top notes as evidence, and token F1 against a
reference answer written before anything was saved. `claude -p` answers, so
an arm can be scored without a provider key.

  python3 bench/answer_real.py --home <home> --port 5761 \\
      --questions bench/real-questions.json --project <path> --out answers.json
"""
import argparse, json, os, subprocess, time, urllib.parse
import agent_real, locomo, score

HERE = os.path.dirname(os.path.abspath(__file__))
MODEL = os.environ.get("BENCH_ANSWER_MODEL", "haiku")


def claude(prompt, cwd):
    for attempt in range(5):
        try:
            r = subprocess.run(
                ["claude", "-p", "--model", MODEL, "--setting-sources", "project",
                 "--no-session-persistence", "--strict-mcp-config", "--mcp-config", '{"mcpServers":{}}',
                 # Nothing that can reach past the notes, delegation
                 # included: "answer from these only" has to be a boundary,
                 # not a request — the transcript the questions came from is
                 # a directory away.
                 "--disallowedTools", "Read", "Glob", "Grep", "Bash", "WebFetch", "WebSearch",
                 "Task", "Edit", "Write", "NotebookEdit",
                 "--output-format", "json"],
                cwd=cwd, input=prompt, capture_output=True, text=True, timeout=900,
                env=agent_real.subscription_env())
            out = json.loads(r.stdout)
        except subprocess.TimeoutExpired as e:
            out = {"is_error": True, "result": str(e)[:200]}
        except ValueError:
            # What `claude -p` said instead of JSON — a bad flag, a refusal —
            # rather than the decoder's own words about column one.
            out = {"is_error": True, "result": (r.stderr or r.stdout)[-200:]}
        if not (out.get("is_error") or str(out.get("result", "")).startswith("API Error")):
            return out.get("result") or ""
        print(f"  retry {attempt + 1}: {str(out.get('result'))[:100]}", flush=True)
        time.sleep(30 * (attempt + 1))
    raise RuntimeError("claude -p kept failing")


def one(q, project, cwd):
    """One question, its own notes and evidence — as bench/locomo.py answers,
    and for the same reason: pooled, a question borrows its neighbour's notes
    and the score stops meaning anything."""
    params = {"q": q["question"], "project": project}
    if os.environ.get("BENCH_RECALL"):
        params["limit"] = os.environ["BENCH_RECALL"]
    hits = locomo.api("/api/search?" + urllib.parse.urlencode(params))["memories"]
    notes = "\n".join(f"- {m['content']}" for m in hits) or "(nothing remembered)"
    evidence, seen = [], set()
    for m in hits[:locomo.EVIDENCE_DEPTH]:
        ref = m.get("source_ref")
        if ref and ref not in seen:
            seen.add(ref)
            try:
                text = locomo.api(f"/api/memories/{m['id']}/evidence")["text"].strip()
            except Exception:  # noqa: BLE001 — a transcript that moved is not an answer
                continue
            if text:
                evidence.append(text)
    ev = ("\nThe conversation those notes came from:\n\n" + "\n---\n".join(evidence)) if evidence else ""
    prompt = ("Answer the question from these notes (and the conversation shown with them) only. "
              "If they do not contain the answer, answer exactly \"I don't know\". Be brief: one "
              "sentence, no preamble.\n\nNotes:\n" + notes + ev + "\n\nQuestion: " + q["question"])
    return claude(prompt, cwd).strip()


def ask(questions, project, cwd):
    return [one(q, project, cwd) for q in questions]


def report(questions, answers, out=None):
    """Score, print and save — one place, so both arms report the same way."""
    rows = []
    for q, a in zip(questions, answers):
        a = str(a or "")
        f1 = score.f1(a, q["answer"])
        # `category` so bench/score.py can read this file back.
        # A category bench/score.py can format, and no verdict: these
        # questions have no judge.
        rows.append({"question": q["question"], "reference": q["answer"], "given": a,
                     "f1": f1, "category": q.get("category", 0), "correct": None})
        print(f"  {f1:4.2f}  {q['question']}\n        → {a}", flush=True)
    print(f"\nF1 {sum(r['f1'] for r in rows) / max(len(rows), 1):.1%} over {len(rows)} questions; "
          f"{sum(r['given'].lower().startswith('i don') for r in rows)} not known")
    if out:
        json.dump(rows, open(out, "w"), indent=1)
    return rows


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--home", required=True)
    ap.add_argument("--port", default="5761")
    ap.add_argument("--questions", default=os.path.join(HERE, "real-questions.json"))
    ap.add_argument("--project", required=True)
    ap.add_argument("--out")
    args = ap.parse_args()

    locomo.DELIAS = f"http://127.0.0.1:{args.port}"
    # Never the home itself: the transcript the questions were written from
    # lives there, and `claude -p` may read the files around it.
    cwd = os.path.join(args.home, "delias-replay")
    os.makedirs(cwd, exist_ok=True)
    agent_real.refuse_project_memory(cwd)
    questions = json.load(open(args.questions))
    report(questions, ask(questions, args.project, cwd), args.out)


if __name__ == "__main__":
    main()
