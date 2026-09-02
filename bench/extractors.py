#!/usr/bin/env python3
"""Which model should extract, measured without a store or a judge.

Counting memories is the wrong measure — a model that writes forty vague
notes beats one that writes twenty useful ones, and the product pays for the
noise at every session start. What matters is whether the answer to a real
question survived the compression, so that is what this counts: of the
conversation's own reference answers, how many are still findable in the text
the model chose to keep.

Deliberately not the whole pipeline. No daemon, no supersede, no recall, no
answerer — a difference here is extraction's alone.

  BENCH_BASE_URL=... BENCH_API_KEY=... \
    python3 bench/extractors.py conv-26 model-a,model-b
"""
import json, os, re, sys, urllib.request
from concurrent.futures import ThreadPoolExecutor
import locomo

BASE = locomo.BASE
KEY = (os.environ.get("BENCH_API_KEY") or os.environ["GEMINI_API_KEY"]).strip().strip('"')
PROMPT = open(os.environ.get("BENCH_EXTRACT_PROMPT") or
              os.path.join(os.path.dirname(__file__), "prompt-general.txt")).read()

# The shape the daemon asks for, kept in step with SHAPE_IN_WORDS and
# MEMORY_SCHEMA in src/llm.rs. Not imported from there because a Python
# transcription of a Rust constant that drifts is still a better trade than
# building a bridge to read it.
SCHEMA = {
    "type": "object", "additionalProperties": False, "required": ["memories"],
    "properties": {"memories": {"type": "array", "items": {
        "type": "object", "additionalProperties": False, "required": ["content"],
        "properties": {"content": {"type": "string"}, "kind": {"type": "string"},
                       "subject": {"type": "string"}, "event_date": {"type": "string"}}}}},
}
SHAPE = ("Return a JSON object with a `memories` array. Each item has `content`, "
         "and may have `kind`, `subject` and `event_date`.")


def extract(model, text):
    body = json.dumps({
        "model": model, "max_completion_tokens": 4096, "reasoning_effort": "low",
        "response_format": {"type": "json_schema", "json_schema": {
            "name": "record_memories", "strict": True, "schema": SCHEMA}},
        "messages": [{"role": "system", "content": f"{PROMPT}\n\n{SHAPE}"},
                     {"role": "user", "content": text}],
    }).encode()
    req = urllib.request.Request(f"{BASE}/chat/completions", body, {
        "content-type": "application/json", "authorization": f"Bearer {KEY}",
        "user-agent": "noesis-bench/1.0"})

    def call():
        # Matches the daemon's own global timeout. A reasoning model can spend
        # two minutes on a single session, and it is fairer to let it than to
        # score it as an empty extraction — though a model that needs that
        # long is disqualified for a job that runs after every session anyway.
        with urllib.request.urlopen(req, timeout=180) as r:
            return json.load(r)["choices"][0]["message"]["content"]

    try:
        content = locomo.with_deadline(call, 200)
    except Exception as e:
        print(f"    {model}: {e}", flush=True)
        return []
    # A model that ignores the schema is not excused: whatever it returned is
    # what the daemon would have had to work with.
    try:
        parsed = json.loads(re.sub(r"^```(?:json)?|```$", "", content.strip(), flags=re.M))
    except Exception:
        return []
    items = parsed.get("memories", parsed) if isinstance(parsed, dict) else parsed
    return [i["content"] if isinstance(i, dict) else str(i) for i in items
            if not isinstance(i, dict) or "content" in i]


def covered(reference, haystack):
    """Is this answer still findable? Sixty per cent of its content words, the
    same crude rule used everywhere else in this directory, applied the same
    way to every model so the comparison is fair even where the rule is not."""
    w = [x for x in re.findall(r"[a-z0-9']+", str(reference).lower()) if len(x) > 2]
    return bool(w) and sum(x in haystack for x in w) / len(w) >= 0.6


sample = next(s for s in json.load(open(os.path.join(os.path.dirname(__file__), "locomo.json")))
              if s["sample_id"] == (sys.argv[1] if len(sys.argv) > 1 else "conv-26"))
models = sys.argv[2].split(",")
conv = sample["conversation"]
sessions = [conv[k] for k in sorted((k for k in conv if re.fullmatch(r"session_\d+", k)),
                                    key=lambda k: int(k.split("_")[1]))]
texts = ["\n".join(f"{t['speaker']}: {t['text']}" for t in s) for s in sessions]
refs = [q["answer"] for q in sample["qa"]
        if q.get("category") != locomo.ADVERSARIAL and q.get("answer")]

print(f"{sample['sample_id']}: {len(texts)} sessions, {len(refs)} answers to keep findable\n")
for m in models:
    with ThreadPoolExecutor(max_workers=locomo.WORKERS) as pool:
        got = [c for batch in pool.map(lambda t: extract(m, t), texts) for c in batch]
    hay = "\n".join(got).lower()
    hits = sum(covered(r, hay) for r in refs)
    chars = sum(len(c) for c in got)
    print(f"  {m:22} {len(got):4} memories, {chars:6} chars   "
          f"answers kept {hits:3}/{len(refs)} = {hits / len(refs):5.1%}", flush=True)
