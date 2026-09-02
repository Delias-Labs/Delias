#!/usr/bin/env python3
"""Fill in the judge verdicts on a results file the run never finished.

A run dies of a quota with every answer written and half the verdicts missing.
Answering again would cost hours and change the answers; grading again costs
ten calls. Regrades the whole file by default rather than only the gaps: two
judges in one column is not a column.

  BENCH_BASE_URL=... BENCH_API_KEY=... BENCH_MODEL=... python3 bench/grade.py FILE
"""
import json, sys, locomo

path = sys.argv[1]
rows = json.load(open(path))
# The two verdicts settled without a judge stay settled: an adversarial
# question is scored on whether it was declined, and a refusal to a real
# question is wrong however it is phrased.
pending = [r for r in rows if not (r["category"] == locomo.ADVERSARIAL or
                                   r["given"].lower().startswith("i don't know"))]
print(f"grading {len(pending)}/{len(rows)} with {locomo.JUDGE_MODEL}", flush=True)
for r, v in zip(pending, locomo.judge([(r["question"], r["reference"], r["given"]) for r in pending])):
    r["correct"] = v
for r in rows:
    if r["correct"] is None:
        r["correct"] = False
json.dump(rows, open(path, "w"), indent=1)
print(f"{sum(r['correct'] for r in rows)}/{len(rows)} correct — written to {path}")
