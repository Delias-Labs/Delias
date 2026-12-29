#!/usr/bin/env python3
"""The agent-writes mode, replayed on LoCoMo: what does memory look like when
the agent in the conversation saves it, instead of an extraction model?

Each session is replayed as the agent would have lived it. Its turns are the
agent's own history; after each of its replies the hooks' arithmetic runs
(salient characters since the last request, each message counted up to 2000,
as the parser does); when a portion is due, the agent is shown the daemon's
own request, word for word from src/hook.rs, and saves through the same
`remember` the MCP tool calls — reconcile, gray-zone questions and all. What a
session says after its last request is lost, as it is in the product.

The request says "a lasting fact about the user or a service"; LoCoMo is two friends
talking, so that phrase is widened the way prompt-general.txt widens the
extraction prompt. Nothing else is changed.

  DELIAS_URL=http://127.0.0.1:5758 BENCH_BASE_URL=... BENCH_API_KEY=... \\
    python3 bench/agent_writes.py --only conv-26
  # then answer from that store, into its own results file:
  DELIAS_URL=... python3 bench/locomo.py --home <home> --only conv-26 \\
    --no-ingest --out agent-writes.json

`--every end` asks once at the end of every session: a ceiling the product
cannot reach, since a session's end is not an event an agent can be kept
from.
"""
import argparse, datetime, json, os, re
import agent_real, locomo

AGENT_MODEL = os.environ.get("BENCH_AGENT_MODEL", "claude-sonnet-5")
HERE = os.path.dirname(os.path.abspath(__file__))
# AGENT_BATCH_CHARS in src/watcher.rs: what the product waits for, after a
# first request that comes earlier there (AGENT_FIRST_CHARS) and not here.
PORTION = 8000


def save_request():
    text = agent_real.save_request()
    coding = "a lasting fact about the user or a service"
    if coding not in text:
        # Silently unchanged, this would ask two friends about their stack.
        raise SystemExit("SAVE_REQUEST no longer holds the phrase this widens; update it")
    return text.replace(coding, "a lasting fact about the user, their life, their work or their plans")


REMEMBER = {"type": "function", "function": {
    "name": "remember",
    # The MCP tool's own description (src/mcp.rs).
    "description": "Store what a different task weeks from now would need and could not "
                   "cheaply find in the code, git log or docs: a decision with its reason, a "
                   "rejected option, a preference or rule the user stated, an outside "
                   "constraint, a trap, or anything the user asks you to remember. Not what "
                   "was done or is pending, nor how the code works now. When a fact replaces "
                   "an older one, reuse its subject.",
    "parameters": {"type": "object", "required": ["content"], "properties": {
        "content": {"type": "string", "description": "The fact, decision, preference or rule — one self-contained sentence."},
        "type": {"type": "string", "description": "episodic (what happened, when) | semantic (facts, preferences) | procedural (how the user works). Defaults to semantic."},
        "subject": {"type": "string", "description": "Short topic key such as \"package manager\", so a later fact on the same topic can replace this one instead of contradicting it."},
        "relation": {"type": "string", "description": "Only when a previous remember asked you: \"same\", \"update\" or \"other\"."},
        "relates_to": {"type": "string", "description": "The id of that stored memory. Give it together with relation."},
    }}}}


def ask_text(neighbours):
    # src/mcp.rs ask_text, verbatim in substance.
    out = "Not saved yet: this is close to what is already stored, and only you can tell how.\n"
    for n in neighbours:
        out += f"\n- {n['id']}: {n['content']}"
    return out + ("\n\nCall remember again with the same content, plus relates_to (one id above) and "
                  "relation: \"same\" if it states the same fact, \"update\" if it replaces that memory "
                  "because something changed, or \"other\" if it is a different fact and both should stay.")


def remember(args, project, said_at=None):
    body = {"content": args.get("content", ""), "type": args.get("type") or "semantic",
            "subject": args.get("subject"), "project": project, "source": "mcp",
            # What src/mcp.rs gives what an agent saves: curated, so it
            # outranks what was extracted passively.
            "confidence": 0.95}
    # The session's own date, as extraction takes it from the transcript: a
    # question about when something happened is otherwise answerable from one
    # arm and not the other.
    if said_at:
        body["said_at"] = said_at
    # Passed through even when only one of the pair is given: the daemon says
    # so plainly, and that is what the agent needs to hear over MCP too.
    for k in ("relation", "relates_to"):
        if args.get(k):
            body[k] = args[k]
    try:
        r = locomo.api("/api/memories", body)
    except locomo.urllib.error.HTTPError as e:
        # The daemon's own words, as the agent would read them over MCP: they
        # say what to correct.
        return f"Error: {e.read().decode('utf-8', 'replace')[:300]}"
    except Exception as e:  # noqa: BLE001
        return f"Error: {e}"
    if r.get("outcome") == "ask":
        return ask_text(r["neighbours"])
    return f"{r.get('outcome', 'saved')}: {r.get('id')}"


def call(messages):
    body = json.dumps({"model": AGENT_MODEL, "messages": messages, "tools": [REMEMBER],
                       "temperature": 0}).encode()
    key = os.environ["BENCH_API_KEY"].strip().strip('"')
    req = locomo.urllib.request.Request(f"{locomo.BASE}/chat/completions", body, {
        "content-type": "application/json", "authorization": f"Bearer {key}",
        "user-agent": "delias-bench/1.0"})
    for attempt in range(6):
        try:
            with locomo.urllib.request.urlopen(req, timeout=180) as r:
                d = json.load(r)
            locomo.note_usage(AGENT_MODEL, d.get("usage"))
            return d["choices"][0]["message"]
        except Exception as e:
            if attempt == 5:
                raise
            print(f"      retry after {e}", flush=True)
            locomo.time.sleep(10 * (attempt + 1))


def epoch(when):
    """The session's date as the store keeps `said_at`: whole seconds."""
    stamp = locomo.to_iso(when)
    if not stamp:
        return None
    return int(datetime.datetime.strptime(stamp, "%Y-%m-%dT%H:%M:%S.%fZ")
               .replace(tzinfo=datetime.timezone.utc).timestamp())


def save(history, since, date, project, stats):
    said_at = epoch(date)
    messages = [{"role": "system", "content":
                 f"You are the assistant in this conversation. Today is {date}."}]
    # The same boundary the real-session harness draws, or the two ask
    # different questions of the same request.
    # Roles strictly alternating, opening on the user: some gateways reject
    # anything else outright, and half these sessions open on the other
    # speaker or end on this one.
    portion = [dict(m) for m in history[since:]]
    if portion:
        portion[0] = dict(portion[0], content=f"{agent_real.BOUNDARY}\n\n{portion[0]['content']}")
    turns = history[:since] + portion
    if turns and turns[0]["role"] != "user":
        turns = [{"role": "user", "content": "(the other speaker opened)"}] + turns
    if turns and turns[-1]["role"] == "user":
        turns[-1] = dict(turns[-1], content=f"{turns[-1]['content']}\n\n{save_request()}")
        messages += turns
    else:
        messages += turns + [{"role": "user", "content": save_request()}]
    stats["asks"] += 1
    for round_ in range(6):  # the agent's turn: tool calls until it stops
        msg = call(messages)
        calls = msg.get("tool_calls") or []
        messages.append({k: v for k, v in msg.items() if k in ("role", "content", "tool_calls")})
        if not calls:
            return
        for c in calls:
            try:
                args = json.loads(c["function"].get("arguments") or "{}")
            except ValueError as e:
                # Handed back rather than raised: a model that cut its own
                # tool call short can correct it, and a run already paid for
                # is not thrown away.
                messages.append({"role": "tool", "tool_call_id": c["id"],
                                 "content": f"Error: arguments were not JSON ({e})"})
                continue
            result = remember(args, project, said_at)
            stats["calls"] += 1
            messages.append({"role": "tool", "tool_call_id": c["id"], "content": result})
        if round_ == 5:
            # Still saving when the turn was cut: those memories are missing
            # from the store, and the run must not read as if it stopped.
            print("      the agent was still saving after six rounds", flush=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--data", default=os.path.join(HERE, "locomo.json"))
    ap.add_argument("--only", required=True)
    ap.add_argument("--every", default=str(PORTION),
                    help="salient characters per request (the product's own by default), or 'end'")
    args = ap.parse_args()

    sample = next(s for s in json.load(open(args.data)) if s["sample_id"] == args.only)
    conv = sample["conversation"]
    project = f"/bench/-bench-{args.only}"
    sessions = sorted((k for k in conv if re.fullmatch(r"session_\d+", k)),
                      key=lambda k: int(k.split("_")[1]))
    held = locomo.api("/api/memories?status=all&limit=1&project="
                      + locomo.urllib.parse.quote(project))
    if held:
        raise SystemExit(f"{project} already holds memories in this store: "
                         "point DELIAS_URL at a fresh daemon")
    every = None if args.every == "end" else int(args.every)
    if every is not None and every <= 0:
        raise SystemExit("--every takes a positive number of characters, or 'end'")
    stats = {"asks": 0, "calls": 0, "lost_chars": 0, "chars": 0}

    for s in sessions:
        date = conv.get(f"{s}_date_time", "")
        history, pending, since = [], 0, 0
        for t in conv[s]:
            role = "user" if t["speaker"] == conv["speaker_a"] else "assistant"
            text = f"{t['speaker']}: {t['text']}"
            history.append({"role": role, "content": text})
            # Counted as the parser counts: an acknowledgement is not a
            # portion's worth of anything.
            counted = 0 if agent_real.is_noise(text, role) else len(agent_real.truncate(text))
            pending += counted
            stats["chars"] += counted
            if every and role == "assistant" and pending >= every:
                save(history, since, date, project, stats)
                pending, since = 0, len(history)
        if every is None and pending:
            save(history, since, date, project, stats)
            pending, since = 0, len(history)
        stats["lost_chars"] += pending
        print(f"  {s}: {stats['asks']} requests, {stats['calls']} remember calls so far", flush=True)

    # The store's own count: a listing caps at a thousand rows.
    total = locomo.api("/api/status")["memories"]["total"]
    print(f"\n{args.only}, every {args.every}: {stats['asks']} requests, {stats['calls']} remember "
          f"calls, {total} memories; {stats['lost_chars'] / max(stats['chars'], 1):.0%} of the "
          f"conversation after the last request")
    print(f"  {AGENT_MODEL}: {locomo.usage_line(AGENT_MODEL)}")


if __name__ == "__main__":
    main()
