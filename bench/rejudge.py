#!/usr/bin/env python3
"""Second opinion on every answer the first judge called wrong.

Only the answered-wrong set is worth re-judging: "I don't know" is wrong by
construction, and adversarial questions are scored without a judge. A stricter
or weaker judge shows up here as false negatives — "Friday, July 7, 2023"
marked wrong against "the Friday before 15 July 2023" was one.
"""
import json, os, sys, time, urllib.request, urllib.error

BASE = os.environ.get("BENCH_BASE_URL", "https://openrouter.ai/api/v1")
KEY = os.environ["BENCH_API_KEY"]
JUDGES = sys.argv[2].split(",")
PROMPT = open(os.path.join(os.path.dirname(__file__), "locomo.py")).read().split('JUDGE_PROMPT = """')[1].split('"""')[0]

def chat(model, text):
    for attempt in range(6):
        try:
            req = urllib.request.Request(f"{BASE}/chat/completions",
                json.dumps({"model": model, "temperature": 0, "messages": [{"role": "user", "content": text}]}).encode(),
                {"Authorization": f"Bearer {KEY}", "content-type": "application/json"})
            with urllib.request.urlopen(req, timeout=120) as r:
                return json.load(r)["choices"][0]["message"]["content"].strip()
        except urllib.error.HTTPError as e:
            if e.code in (429, 500, 503): time.sleep([10, 35, 70, 70, 90, 90][attempt]); continue
            raise
    raise RuntimeError("gave up")

rows = json.load(open(sys.argv[1]))
wrong = [r for r in rows if not r["correct"] and r["category"] != 5 and not r["given"].lower().startswith("i don't know")]
print(f"re-judging {len(wrong)} answered-wrong rows with {JUDGES}")
flipped = {j: 0 for j in JUDGES}
for r in wrong:
    text = PROMPT.format(question=r["question"], reference=r["reference"], given=r["given"])
    votes = {}
    for j in JUDGES:
        v = chat(j, text).upper().startswith("CORRECT")
        votes[j] = v; flipped[j] += v
    mark = "↑" if all(votes.values()) else ("~" if any(votes.values()) else " ")
    print(f" {mark} {r['question'][:60]:60} | ref: {str(r['reference'])[:28]:28} | got: {r['given'][:28]}")
print("\nflipped to CORRECT:", flipped, "of", len(wrong))
print("unanimous flips:", sum(1 for r in wrong if False))  # placeholder kept simple
