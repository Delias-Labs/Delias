#!/usr/bin/env python3
"""Does the judge agree with other judges?

Every judged figure in this directory rests on one model's opinion, and that
model was picked by inertia rather than by measurement. This re-grades the
same answers with judges from other families and reports where they differ.

Agreement is the whole output. A judge that agrees with two others is not
proved right — they can share a bias — but one that disagrees with both is
not a metric, it is a mood.

  BENCH_BASE_URL=... BENCH_API_KEY=... \
    python3 bench/judges.py results.json judge-a,judge-b,judge-c
"""
import json, sys, locomo

rows = json.load(open(sys.argv[1]))
judges = sys.argv[2].split(",")
# Adversarial questions are scored without a judge, and a refusal is wrong by
# construction: neither tells us anything about a judge.
items = [
    r
    for r in rows
    if r["category"] != locomo.ADVERSARIAL
    and not r["given"].lower().startswith("i don't know")
]
print(f"{len(items)} judgeable answers from {sys.argv[1]}\n")

verdicts = {}
for j in judges:
    locomo.JUDGE_MODEL = j
    verdicts[j] = locomo.judge([(r["question"], r["reference"], r["given"]) for r in items])
    passed = sum(verdicts[j])
    print(f"  {j:22} passes {passed:3}/{len(items)} = {passed / len(items):5.1%}   {locomo.usage_line(j)}")

print("\npairwise agreement:")
for i, a in enumerate(judges):
    for b in judges[i + 1 :]:
        same = sum(x == y for x, y in zip(verdicts[a], verdicts[b]))
        print(f"  {a:22} vs {b:22} {same / len(items):6.1%}")

split = [
    (r, {j: verdicts[j][i] for j in judges})
    for i, r in enumerate(items)
    if len(set(verdicts[j][i] for j in judges)) > 1
]
print(f"\n{len(split)} answers the judges disagree about:")
for r, v in split[:15]:
    who = " ".join(f"{j.split('-')[0]}:{'Y' if v[j] else 'n'}" for j in judges)
    print(f"  {who}  Q: {r['question'][:48]}\n      ref: {str(r['reference'])[:56]}\n      got: {r['given'][:56]}")
