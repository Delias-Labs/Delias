"""Ask a chat model the gray-zone question on bench/gray-zone-pairs.tsv.

The question is the one a System One classifier would get: stored memory,
candidate memory, one choice among same / update / other / unsure. Run it to
see how well the extraction model a user already has answers it, before
reaching for a dedicated classifier.

    set -a; . ./.env; set +a
    python3 bench/gray_zone_llm.py [model]
"""
import concurrent.futures, json, os, re, sys, urllib.request

MODEL = sys.argv[1] if len(sys.argv) > 1 else "deepseek-v4.1-flash"
HERE = os.path.dirname(os.path.abspath(__file__))

SYSTEM = """You compare two memories an assistant keeps about a user and their project.
STORED is already in memory. CANDIDATE was just learned.
Answer with JSON {"relation": "<one of the options>"} and nothing else.

Options:
- "same": CANDIDATE states the same fact as STORED, with the same values, in other words.
- "update": CANDIDATE is about the same subject and the same attribute as STORED, but gives a
  new or changed value, so STORED is no longer true and CANDIDATE replaces it.
- "other": CANDIDATE is a different fact: a different attribute, a different person or thing,
  or something that can be true alongside STORED.
- "unsure": you cannot tell."""

key, base = os.environ["TOKENATOR_KEY"], os.environ["TOKENATOR_OPENAI_URL"]


def ask(stored, candidate):
    body = json.dumps({
        "model": MODEL, "max_completion_tokens": 200, "reasoning_effort": "low",
        "response_format": {"type": "json_object"},
        "messages": [{"role": "system", "content": SYSTEM},
                     {"role": "user", "content": f"STORED: {stored}\nCANDIDATE: {candidate}"}],
    }).encode()
    req = urllib.request.Request(f"{base}/chat/completions", body, {
        "content-type": "application/json", "authorization": f"Bearer {key}",
        "user-agent": "noesis-bench/1.0"})
    out = json.load(urllib.request.urlopen(req, timeout=120))
    text = out["choices"][0]["message"]["content"] or ""
    m = re.search(r'"relation"\s*:\s*"(\w+)"', text)
    u = out.get("usage", {})
    return (m.group(1) if m else "unparsed"), u.get("prompt_tokens", 0), u.get("completion_tokens", 0)


pairs = [l.rstrip("\n").split("\t") for l in open(f"{HERE}/gray-zone-pairs.tsv")
         if l.strip() and not l.startswith("#")]
with concurrent.futures.ThreadPoolExecutor(6) as pool:
    answers = list(pool.map(lambda p: ask(p[1], p[2]), pairs))

label = {"same": "same", "new": "update", "other": "other"}
tin = tout = 0
confusion = {}
for (gold, a, b), (got, i, o) in zip(pairs, answers):
    tin, tout = tin + i, tout + o
    confusion[(label[gold], got)] = confusion.get((label[gold], got), 0) + 1
    if label[gold] != got:
        print(f"  wrong: {label[gold]:6} -> {got:8} {a} | {b}")

print(f"\n{MODEL}: {sum(v for (g, p), v in confusion.items() if g == p)}/{len(pairs)} right")
for g in ["same", "update", "other"]:
    row = {p: v for (gg, p), v in confusion.items() if gg == g}
    print(f"  {g:6} -> {row}")
said_update = sum(v for (g, p), v in confusion.items() if p == "update")
wrong_update = sum(v for (g, p), v in confusion.items() if p == "update" and g != "update")
print(f"supersedes: {said_update}, of which wrong (a fact hidden that should stay): {wrong_update}")
print(f"tokens per call: {tin / len(pairs):.0f} in, {tout / len(pairs):.0f} out")
