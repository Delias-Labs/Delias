#!/usr/bin/env python3
"""Second opinion on every answer the first judge called wrong.

Only the answered-wrong set is worth re-judging: "I don't know" is wrong by
construction, and adversarial questions are scored without a judge. A stricter
or weaker judge shows up here as false negatives — "Friday, July 7, 2023"
marked wrong against "the Friday before 15 July 2023" was one.
"""
import json, sys, locomo

JUDGES = sys.argv[2].split(",")
rows = json.load(open(sys.argv[1]))
wrong = [r for r in rows if not r["correct"] and r["category"] != 5 and not r["given"].lower().startswith("i don't know")]
print(f"re-judging {len(wrong)} answered-wrong rows with {JUDGES}")
verdicts = {}
for j in JUDGES:
    locomo.JUDGE_MODEL = j
    verdicts[j] = locomo.judge([(r["question"], r["reference"], r["given"]) for r in wrong])
votes = list(zip(*verdicts.values()))
for r, v in zip(wrong, votes):
    mark = "↑" if all(v) else ("~" if any(v) else " ")
    print(f" {mark} {r['question'][:60]:60} | ref: {str(r['reference'])[:28]:28} | got: {r['given'][:28]}")
print("\nflipped to CORRECT:", {j: sum(v) for j, v in verdicts.items()}, "of", len(wrong))
print("unanimous flips:", sum(map(all, votes)))
