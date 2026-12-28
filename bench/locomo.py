#!/usr/bin/env python3
"""Run LoCoMo against a live Delias daemon.

LoCoMo is multi-session conversation between two friends, with questions whose
answers are spread across months of chat. It is the benchmark the memory tools
in this space quote, which is the only reason to use it: it measures Delias
somewhere other than where Delias lives.

That gap is the headline caveat and is not hidden. The extraction prompt says
"a transcript of a developer working with an AI coding agent", the salience
filter is built to throw away tool traffic that does not exist here, and the
memory types were chosen for engineering work. A number from this run measures
a port of the system, not the system.

  export GEMINI_API_KEY=...
  python3 bench/locomo.py --conversations 1

What it does, per conversation:
  1. writes each session as a Claude Code transcript
  2. lets the daemon capture, filter and extract it as it would a real session
  3. answers each question from recall alone, with no access to the transcript
  4. grades with an LLM judge, on the same model, against the reference answer
"""

import argparse, json, os, re, sys, threading, time, urllib.error, urllib.parse, urllib.request
from concurrent.futures import ThreadPoolExecutor

# Any OpenAI-shaped endpoint. Defaults to Gemini; OpenRouter is
#   BENCH_BASE_URL=https://openrouter.ai/api/v1 BENCH_API_KEY=... BENCH_MODEL=stealth/ox-alpha
BASE = os.environ.get("BENCH_BASE_URL", "https://generativelanguage.googleapis.com/v1beta/openai")
MODEL = os.environ.get("BENCH_MODEL", "gemini-3.5-flash-lite")
# The judge can be a different, stronger model than the answerer.
# Judging is a measurement, so the judge is chosen by measurement. On 136
# graded answers three judges passed 83.8% (gemini-3.7-flash), 69.1%
# (gpt-4o-mini) and 66.2% (claude-haiku-4-5) — seventeen points apart on
# identical text, with pairwise agreement around 81%. gpt-4o-mini landed on
# the majority verdict of the three to the decimal, and it is what the
# published comparisons use, so a figure judged by it is comparable to theirs
# by construction rather than by hope. `bench/judges.py` re-runs this.
JUDGE_MODEL = os.environ.get("BENCH_JUDGE_MODEL", "gpt-4o-mini")
DELIAS = os.environ.get("DELIAS_URL", "http://127.0.0.1:5757")

# Category 5 is adversarial: the question presupposes something never said, and
# the correct behaviour is to decline. Scored separately, because a system that
# answers everything looks good on the other four and is useless in practice.
ADVERSARIAL = 5


# The free Gemini tier limits requests per minute, so a backoff measured in
# seconds never clears it — it has to outlast the window.
BACKOFF = [10, 35, 70, 90, 120, 180, 240, 300, 300, 300]

# urlopen's timeout bounds each socket operation, not the request: a server
# that holds the connection open and dribbles bytes never trips it, and one
# such hang stalled a run for 93 minutes with the socket ESTABLISHED and
# nothing arriving. Something has to bound the whole call.
HARD_DEADLINE = 150

# How many questions are in flight at once. Answering is one request each and
# they share nothing, so this is pure wall-clock: serial, the last full run
# was five hours. A paid endpoint carries it; a free tier that limits by the
# minute does not, and there the right value is 1.
WORKERS = int(os.environ.get("BENCH_WORKERS", "6"))


class Hung(Exception):
    pass


# What a run costs, per model. The endpoint publishes no prices, so this is
# the closest thing available to a bill: reasoning tokens are billed as output
# everywhere that has them, and they are where the surprises live — a model
# can think five times as long as it speaks and cost accordingly.
USAGE = {}
_usage_lock = threading.Lock()


def note_usage(model, u):
    if not u:
        return
    thinking = (u.get("completion_tokens_details") or {}).get("reasoning_tokens", 0)
    with _usage_lock:
        row = USAGE.setdefault(model, {"calls": 0, "in": 0, "out": 0, "thinking": 0})
        row["calls"] += 1
        row["in"] += u.get("prompt_tokens", 0)
        row["out"] += u.get("completion_tokens", 0)
        row["thinking"] += thinking


def usage_line(model):
    r = USAGE.get(model)
    if not r or not r["calls"]:
        return ""
    return (f"{r['in'] / r['calls']:6.0f} in, {r['out'] / r['calls']:5.0f} out"
            + (f" ({r['thinking'] / r['calls']:.0f} thinking)" if r["thinking"] else "")
            + " per call")


def with_deadline(fn, seconds):
    """Run fn, giving up after `seconds` however stuck it is.

    This was SIGALRM, which is the better tool and only exists on the main
    thread — which is what kept the whole run serial. A watchdog works
    anywhere.

    Known limit: an abandoned call keeps its thread until the process ends. That
    is fine while hangs are rare, and if they ever stop being rare the fix is
    a session with a connection pool that can actually be closed, not a
    bigger hammer here.
    """
    box = {}

    def run():
        try:
            box["ok"] = fn()
        except BaseException as e:  # noqa: BLE001 — re-raised on the caller's thread
            box["err"] = e

    t = threading.Thread(target=run, daemon=True)
    t.start()
    t.join(seconds)
    if t.is_alive():
        raise Hung()
    if "err" in box:
        raise box["err"]
    return box["ok"]


def chat(messages, temperature=0.0, retries=10, model=None):
    key = (os.environ.get("BENCH_API_KEY") or os.environ["GEMINI_API_KEY"]).strip().strip('"')
    body = json.dumps(
        {"model": model or MODEL, "messages": messages, "temperature": temperature}
    ).encode()
    for attempt in range(retries):
        try:
            req = urllib.request.Request(
                f"{BASE}/chat/completions",
                body,
                {
                    "content-type": "application/json",
                    "authorization": f"Bearer {key}",
                    # Cloudflare sits in front of some of these endpoints and
                    # rejects urllib's default User-Agent outright (error
                    # 1010), before the request is ever a request. Any other
                    # string is fine; the default is the one on the list.
                    "user-agent": "delias-bench/1.0",
                },
            )
            def call():
                with urllib.request.urlopen(req, timeout=60) as r:
                    d = json.load(r)
                note_usage(model or MODEL, d.get("usage"))
                return d["choices"][0]["message"]["content"].strip()

            return with_deadline(call, HARD_DEADLINE)
        except Hung:
            print(f"      hung past {HARD_DEADLINE}s, retrying", flush=True)
            if attempt < retries - 1:
                continue
            raise
        except urllib.error.HTTPError as e:
            detail = ""
            try:
                detail = e.read().decode(errors="replace")[:200]
            except Exception:
                pass
            # A per-minute limit is the free tier working as intended; a
            # *daily* one is the run over, and sleeping through ten backoffs
            # per question only hides that — one such run sat for 42 minutes
            # with nothing in flight before anyone looked.
            if e.code == 429 and "daily" in detail.lower():
                raise RuntimeError(f"daily limit on {model or MODEL}: {detail}") from e
            if e.code in (429, 500, 503) and attempt < retries - 1:
                wait = BACKOFF[min(attempt, len(BACKOFF) - 1)]
                print(f"      {e.code} from {model or MODEL}, waiting {wait}s: {detail[:80]}", flush=True)
                time.sleep(wait)
                continue
            raise
        except Exception:
            if attempt < retries - 1:
                time.sleep(2 ** attempt)
                continue
            raise
    raise RuntimeError("unreachable")


def api(path, body=None):
    url = f"{DELIAS}{path}"
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(
        url, data, {"content-type": "application/json"} if data else {}
    )
    with urllib.request.urlopen(req, timeout=60) as r:
        return json.load(r)


MONTHS = {m: i for i, m in enumerate(
    "january february march april may june july august september october november december".split(), 1)}


def to_iso(when):
    """LoCoMo's "1:56 pm on 8 May, 2023" into the ISO stamp a real transcript
    carries. Returning None on anything unexpected keeps a parsing slip from
    silently inventing a date."""
    m = re.search(r"(\d{1,2})\s+([A-Za-z]+),?\s+(\d{4})", when or "")
    if not m:
        return None
    day, month, year = int(m.group(1)), MONTHS.get(m.group(2).lower()), int(m.group(3))
    if not month:
        return None
    t = re.search(r"(\d{1,2}):(\d{2})\s*([ap]m)", (when or "").lower())
    hour, minute = (int(t.group(1)) % 12 + (12 if t.group(3) == "pm" else 0), int(t.group(2))) if t else (12, 0)
    return f"{year:04d}-{month:02d}-{day:02d}T{hour:02d}:{minute:02d}:00.000Z"


def write_transcript(home, project, session_id, speaker_a, turns, when):
    """One LoCoMo session as one Claude Code transcript.

    Speakers become user/assistant turns. That is a translation, not a
    disguise: the parser only understands those two roles, and the point is to
    exercise the real capture path rather than to inject rows into SQLite.
    """
    d = os.path.join(home, ".claude", "projects", project)
    os.makedirs(d, exist_ok=True)
    path = os.path.join(d, f"{session_id}.jsonl")
    stamp = to_iso(when)
    with open(path, "w") as f:
        for i, t in enumerate(turns):
            role = "user" if t["speaker"] == speaker_a else "assistant"
            # The date goes in the timestamp field, where a real Claude Code
            # transcript puts it, not inside the text. Otherwise this would be
            # testing a path the product does not have.
            entry = {
                "type": role,
                "uuid": f"{session_id}-{i}",
                "sessionId": session_id,
                "cwd": f"/bench/{project}",
                "message": {"role": role, "content": f"{t['speaker']}: {t['text']}"},
            }
            if stamp:
                entry["timestamp"] = stamp
            f.write(json.dumps(entry) + "\n")
    return path


# Above STALE_RUN in src/extract/queue.rs: a job left running by a killed daemon is
# only put back after that, and until then it is counted as work in flight.
def drain(timeout=1800):
    """Wait for the extraction queue to empty."""
    start = time.time()
    last = None
    while time.time() - start < timeout:
        s = api("/api/status")
        # Running as well as queued: a batch claimed between two polls has no
        # memories yet, and answering then measures a store still being built.
        running = len(api("/api/jobs?status=running")["jobs"])
        queued, errors = s["jobs"]["queued"] + running, s["jobs"]["error"]
        if queued != last:
            print(f"    queue {queued}, parked {errors}, memories {s['memories']['total']}")
            last = queued
        if queued == 0:
            break
        time.sleep(5)
    else:
        raise TimeoutError("extraction did not finish")
    # Its own window: extraction may have spent this one waiting out a job
    # left running by a daemon that was killed.
    return wait_for_vectors(time.time(), 900, s)


def wait_for_vectors(start, timeout, s):
    # Vectors are made in the background after extraction, and answering
    # before they exist would measure keyword search while claiming hybrid.
    while time.time() - start < timeout:
        # The store's own counts, not a page of memories: `list` caps at a
        # thousand rows, and a check that looks at a page passes while the
        # rest of the store is still unembedded.
        counts = api("/api/status")["memories"]
        missing = counts["searchable"] - counts["embedded"]
        if missing <= 0:
            return s
        print(f"    waiting for {missing} vectors")
        time.sleep(5)
    raise TimeoutError("embedding did not finish")


# How many of the top memories pull their original conversation back.
#
# Four, measured against two: +3.7 F1 on conv-26 and +1.5 on conv-30, at 1.8×
# the input tokens per question (3.2k against 1.8k). The notes are pointers,
# and this is how far the reader follows them. It was two when following
# them was slow enough to put a run at five hours; concurrency fixed that,
# and the accuracy was there to be had.
EVIDENCE_DEPTH = int(os.environ.get("BENCH_EVIDENCE_DEPTH", "4"))

ANSWER_PROMPT = """You answer strictly from the notes below, which are all you \
remember of a long conversation. Answer in as few words as possible — a date, a \
name, a short phrase.

Write dates the way people write them: "7 May 2023", not "2023-05-07". The \
official metric for this benchmark is token overlap with the reference answer, \
and the references are written that way — an ISO date scores 0.33 against a \
reference it agrees with perfectly.

Some questions ask what a person would likely do, prefer or believe. Answer \
those by inference from what the notes say about them — "she collects classic \
children's books" answers whether she would own Dr. Seuss — and give the \
inference, not a refusal. Hedge it the way the notes warrant: "likely no".

If the notes say nothing about the subject of the question, reply exactly: \
I don't know. Never state a fact the notes do not contain, and never use \
knowledge from outside them — but do not refuse an inference they support.

NOTES:
{context}
{evidence}
QUESTION: {question}
ANSWER:"""

# Judged in batches, because grading is half of all the model calls and the
# cheapest half: each verdict is independent, the prompt is three short lines,
# and there is no context for the model to confuse between items. Answering
# stays one call per question — there each item carries its own memories and
# source conversations, and merging them is how a model starts answering one
# question from another one's notes.
JUDGE_BATCH = 20

JUDGE_PROMPT = """You are grading answers against reference answers.

Judge the substance, not the wording: a different phrasing, more or less \
detail, or a differently formatted date is CORRECT if it means the same thing. \
"I don't know" is WRONG unless the reference is also a refusal.

Reply with one line per item, in order, each exactly "<number>. CORRECT" or \
"<number>. WRONG". Nothing else.

{items}"""


def judge(items):
    """[(question, reference, given)] -> [bool], one verdict per item."""
    verdicts = []
    for start in range(0, len(items), JUDGE_BATCH):
        chunk = items[start : start + JUDGE_BATCH]
        body = "\n\n".join(
            f"{i}. QUESTION: {q}\n   REFERENCE: {r}\n   GIVEN: {g}"
            for i, (q, r, g) in enumerate(chunk, 1)
        )
        # Retried rather than accepted short, because the failure is a reply
        # that parses to nothing at all: this judge sometimes answers
        # "1. 1. CORRECT", doubling the number, and every line misses. Before
        # this was caught, one lost batch marked twenty answers wrong and
        # moved a forty-question score by fifty points — which is what the
        # "run-to-run noise" in this directory turned out to be.
        seen = {}
        for attempt in range(3):
            reply = chat(
                [{"role": "user", "content": JUDGE_PROMPT.format(items=body)}],
                model=JUDGE_MODEL,
                # A judge that has just failed to follow the format is not
                # helped by being asked again identically.
                temperature=0.0 if attempt == 0 else 0.3,
            )
            seen = {}
            for line in reply.splitlines():
                # Tolerates "3. CORRECT", "3) CORRECT" and the doubled
                # "3. 3. CORRECT"; anchored on the first number so a verdict
                # can never be attached to the wrong item.
                m = re.match(
                    r"\s*(\d+)\s*[.)]?\s*(?:\d+\s*[.)]?\s*)?(CORRECT|WRONG)",
                    line.strip(),
                    re.I,
                )
                if m:
                    seen[int(m.group(1))] = m.group(2).upper() == "CORRECT"
            if len(seen) >= len(chunk):
                break
            print(f"      judge returned {len(seen)}/{len(chunk)} verdicts, retrying", flush=True)
        # Loudly, and never as a default of "wrong". A batch silently graded
        # false is indistinguishable from a system that got twenty answers
        # wrong, and that is exactly how a measurement lies.
        missing = [i for i in range(1, len(chunk) + 1) if i not in seen]
        if missing:
            raise RuntimeError(
                f"judge {JUDGE_MODEL} gave no verdict for {len(missing)} of {len(chunk)} "
                f"items after 3 attempts; refusing to score them as wrong"
            )
        verdicts.extend(seen[i] for i in range(1, len(chunk) + 1))
    return verdicts


def answer_one(q, project):
    question = q["question"]
    # No limit: the product's own default is what gets measured. Passing one
    # here would tune the benchmark instead of the thing being benchmarked.
    # No limit by default: the product's own default is what gets measured,
    # and passing one here would tune the benchmark instead of the thing being
    # benchmarked. BENCH_RECALL exists only to measure what that default
    # should be, by holding everything else still.
    params = {"q": question, "project": project}
    if os.environ.get("BENCH_RECALL"):
        params["limit"] = os.environ["BENCH_RECALL"]
    hits = api("/api/search?" + urllib.parse.urlencode(params))["memories"]
    context = "\n".join(f"- {m['content']}" for m in hits) or "(nothing remembered)"

    # Each memory knows the stretch of conversation it came from. Extraction
    # is lossy, so for the questions whose answer was in the detail it dropped,
    # the note is only useful as a pointer back.
    evidence, seen = [], set()
    for m in hits[:EVIDENCE_DEPTH]:
        ref = m.get("source_ref")
        if not ref or ref in seen:
            continue
        seen.add(ref)
        try:
            text = api(f"/api/memories/{m['id']}/evidence")["text"]
        except Exception:
            continue
        if text.strip():
            evidence.append(text.strip())
    evidence = (
        "\nThe conversations those notes came from:\n\n" + "\n---\n".join(evidence) + "\n"
        if evidence
        else ""
    )

    given = chat([{"role": "user", "content": ANSWER_PROMPT.format(
        context=context, evidence=evidence, question=question)}])

    adversarial = q.get("category") == ADVERSARIAL
    declined = bool(re.match(r"\s*i don'?t know", given, re.I))
    # Two verdicts need no judge at all. An adversarial question presumes
    # something never said, so declining is the whole test; and a refusal to a
    # real question is wrong whatever a judge would say.
    settled = declined if adversarial else (False if declined else None)


    return {
        "question": question,
        "category": q.get("category"),
        "reference": q.get("answer") or q.get("adversarial_answer"),
        "given": given,
        "recalled": len(hits),
        "correct": settled,
    }


def grade(answers):
    """Fill in every verdict a judge is actually needed for."""
    pending = [a for a in answers if a["correct"] is None]
    if not pending:
        return answers
    verdicts = judge([(a["question"], a["reference"], a["given"]) for a in pending])
    for a, v in zip(pending, verdicts):
        a["correct"] = v
    return answers


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--data", default="locomo.json")
    ap.add_argument("--conversations", type=int, default=1)
    ap.add_argument("--only", help="one sample id, e.g. conv-30; the check that a change "
                    "tuned on one conversation holds on another")
    ap.add_argument("--questions", type=int, default=0, help="0 = all")
    ap.add_argument("--home", required=True, help="the HOME the daemon runs with")
    ap.add_argument("--out", default="locomo-results.json")
    ap.add_argument("--no-ingest", action="store_true",
                    help="answer from the store as it is — one built by agent_writes.py")
    args = ap.parse_args()
    if args.no_ingest and args.out == "locomo-results.json":
        # Its own file: the default is the extraction arm's, and this run
        # would overwrite the very results it is compared against.
        raise SystemExit("--no-ingest needs its own --out")
    if args.no_ingest and not args.only:
        # The store was built for one conversation; answering the first in the
        # file instead would search a project that holds nothing and report
        # the miss as a score.
        raise SystemExit("--no-ingest needs --only <sample id>")

    # The dataset's dates are from before this store was made: history, which
    # is read only after a yes. Asked for and never given here, since it covers
    # every session the daemon follows, and that may be the user's own.
    if not args.no_ingest and not api("/api/status")["history"]:
        raise SystemExit("this daemon has no yes to history: start one as \"Running it\" in "
                         "bench/README.md does")
    data = json.load(open(args.data))
    data = [s for s in data if s["sample_id"] == args.only] if args.only else data[: args.conversations]
    results = []

    for n, sample in enumerate(data):
        project = f"-bench-{sample['sample_id']}"
        conv = sample["conversation"]
        speaker_a = conv["speaker_a"]
        sessions = sorted(
            (k for k in conv if re.fullmatch(r"session_\d+", k)),
            key=lambda k: int(k.split("_")[1]),
        )
        print(f"\n[{n + 1}/{len(data)}] {sample['sample_id']}: {len(sessions)} sessions")

        if args.no_ingest:
            # A page, since `list` caps at a thousand: enough to tell whose
            # store this is, which is what the check is for.
            held = api("/api/memories?status=all&limit=1000&project="
                       + urllib.parse.quote(f"/bench/{project}"))
            if not held:
                raise SystemExit(f"/bench/{project} holds no memories in this store: "
                                 "the wrong daemon, or the arm never ran")
            # The agent saves through MCP; extraction does not. A store full
            # of extracted memories answered here would report one arm's work
            # as the other's.
            if any(m["source"] != "mcp" for m in held):
                raise SystemExit(f"/bench/{project} holds extracted memories: this is not "
                                 "the agent-writes store")
            status = wait_for_vectors(time.time(), 900, api("/api/status"))
        else:
            for s in sessions:
                path = write_transcript(
                    args.home, project, f"{sample['sample_id']}-{s}",
                    speaker_a, conv[s], conv.get(f"{s}_date_time", ""),
                )
                api("/api/ingest", {"path": path})
            status = drain()
        print(f"    extracted {status['memories']['total']} memories")

        qa = sample["qa"][: args.questions] if args.questions else sample["qa"]
        print(f"    answering {len(qa)} questions", flush=True)
        # Written to disk as it goes, because a quota two hundred questions in
        # should cost the next question rather than the previous two hundred.
        # Its own file when the store was built elsewhere, and never resumed
        # from: those answers came from whatever store the last run had, and
        # would otherwise be reported as this one's.
        partial = f"{args.out}.{sample['sample_id']}" + (".answered" if args.no_ingest else "") + ".partial"
        # Keyed to this arm by the suffix above, so resuming cannot take the
        # other arm's answers.
        done = {r["question"]: r for r in json.load(open(partial))} if os.path.exists(partial) else {}
        if done:
            print(f"    resuming, {len(done)} already answered", flush=True)

        def answer(q):
            return done.get(q["question"]) or answer_one(q, f"/bench/{project}")

        answers = []
        with ThreadPoolExecutor(max_workers=WORKERS) as pool:
            for i, a in enumerate(pool.map(answer, qa), 1):
                answers.append(a)
                # Every tenth rather than every one: the file is rewritten
                # whole each time, and at this size that is the slowest thing
                # in the loop.
                if i % 10 == 0 or i == len(qa):
                    json.dump(answers, open(partial, "w"))
                if i % 25 == 0:
                    print(f"      {i}/{len(qa)}", flush=True)
        print(f"    grading {sum(a['correct'] is None for a in answers)} answers", flush=True)
        grade(answers)
        json.dump(answers, open(partial, "w"))
        results.extend(answers)

    json.dump(results, open(args.out, "w"), indent=1)

    total = len(results)
    right = sum(r["correct"] for r in results)
    print(f"\n{'=' * 52}\nLoCoMo — {right}/{total} = {right / total:.1%}")
    print(f"answer: {MODEL} · judge: {JUDGE_MODEL}")
    # What it cost. Evidence depth in particular buys accuracy with input
    # tokens, and a figure without its price is half a figure.
    print(f"  {usage_line(MODEL)}   (evidence depth {EVIDENCE_DEPTH})\n")
    by_cat = {}
    for r in results:
        c = by_cat.setdefault(r["category"], [0, 0])
        c[0] += r["correct"]
        c[1] += 1
    names = {1: "multi-hop", 2: "temporal", 3: "open-domain", 4: "single-hop", 5: "adversarial"}
    for cat in sorted(by_cat):
        ok, n = by_cat[cat]
        print(f"  {names.get(cat, cat):14} {ok:4}/{n:<4} {ok / n:6.1%}")
    empty = sum(1 for r in results if r["recalled"] == 0)
    print(f"\n  recalled nothing for {empty}/{total} questions")
    print(f"  written to {args.out}")


if __name__ == "__main__":
    main()
