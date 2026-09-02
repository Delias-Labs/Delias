#!/usr/bin/env python3
"""Which model should answer, measured on one store that does not change.

Extraction and answering are two different jobs and the same model does both
by default, so a bad score says nothing about which half is bad. This holds
the memories still — same store, same questions, same judge — and varies only
the model doing the answering.

  BENCH_BASE_URL=... BENCH_API_KEY=... \
    python3 bench/answerers.py conv-26 40 model-a,model-b,model-c
"""
import json, os, sys, locomo

project = sys.argv[1] if len(sys.argv) > 1 else "conv-26"
n = int(sys.argv[2]) if len(sys.argv) > 2 else 40
models = sys.argv[3].split(",") if len(sys.argv) > 3 else [locomo.MODEL]

# One judge for every candidate. A model grading its own answers alongside
# rivals grading theirs would measure something else entirely.
JUDGE = os.environ.get("BENCH_JUDGE_MODEL", "gemini-3.7-flash")

data = next(s for s in json.load(open(os.path.join(os.path.dirname(__file__), "locomo.json")))
            if s["sample_id"] == project)
# Adversarial questions are scored without a judge and reward refusing, so a
# mix of them would let a timid model win by declining everything.
qa = [q for q in data["qa"] if q.get("category") != locomo.ADVERSARIAL][:n]
scope = f"/bench/-bench-{project}"

print(f"{len(qa)} questions, store {scope}, judge {JUDGE}\n")
rows = {}
for m in models:
    locomo.MODEL = locomo.JUDGE_MODEL = m
    answers = list(locomo.ThreadPoolExecutor(max_workers=locomo.WORKERS).map(
        lambda q: locomo.answer_one(q, scope), qa))
    locomo.JUDGE_MODEL = JUDGE
    locomo.grade(answers)
    idk = sum(a["given"].lower().startswith("i don't know") for a in answers)
    ok = sum(a["correct"] for a in answers)
    rows[m] = (ok, idk)
    print(f"  {m:22} {ok:3}/{len(qa)} = {ok / len(qa):5.1%}   "
          f"I don't know: {idk:2}   {locomo.usage_line(m)}", flush=True)
    json.dump(answers, open(f"/tmp/answerers-{m.replace('/', '-')}.json", "w"), indent=1)


def spend(m):
    r = locomo.USAGE.get(m)
    return (r["in"] + r["out"]) / max(r["calls"], 1) if r else 0


# Ties go to the cheaper model, and near-ties too: one question in forty is
# well inside the judge's own noise, and a model that costs twice as much for
# it is not better, it is more expensive.
NOISE = 1
best = min((m for m in rows if rows[m][0] >= max(r[0] for r in rows.values()) - NOISE),
           key=spend)
print(f"\nbest answerer: {best}"
      f"{'  (within a question of the top, and cheaper)' if rows[best][0] < max(r[0] for r in rows.values()) else ''}")
