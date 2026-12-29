#!/usr/bin/env python3
"""An OpenAI-compatible endpoint backed by `claude -p`.

Point the daemon's extraction at this (`DELIAS_EXTRACT_BASE_URL`) and the real
pipeline runs — batching, reconcile, supersede, the gray-zone question — with
the user's own subscription model doing the reading, instead of a provider
key. That is what makes the extraction arm comparable with the agent-writes
arm: same model, same session, only the route differs.

The daemon asks for JSON against a schema; `claude -p` answers with text, so
the schema is put in the prompt and the answer is returned as the message
content, which the daemon already decodes leniently.

  python3 bench/claude_shim.py --port 5762 --model sonnet --cwd /tmp/shim
"""
import argparse, hashlib, json, re, subprocess, sys, threading, time
import agent_real
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ARGS = None
LOCK = threading.Lock()
SLOTS = threading.Lock()
CALLS = {"n": 0, "failed": 0}
# A `claude -p` call over a whole extraction batch takes longer than the
# daemon waits for a provider. So the first call starts the work and answers
# "busy" — which the daemon treats as an outage and retries — and the retry
# is served from here the moment it is ready.
PENDING = {}


def ask(prompt):
    # One at a time: this stands in for a provider, and a session's worth of
    # parallel `claude -p` processes is neither cheap nor faster.
    with LOCK:
        for attempt in range(3):
            try:
                r = subprocess.run(
                    ["claude", "-p", "--model", ARGS.model, "--setting-sources", "project",
                     "--strict-mcp-config", "--mcp-config", '{"mcpServers":{}}',
                     # Not written to ~/.claude/projects, where the user's own
                     # daemon would capture it as a session of theirs.
                     "--no-session-persistence",
                     "--output-format", "json"],
                    cwd=ARGS.cwd, input=prompt, capture_output=True, text=True, timeout=900,
                    env=agent_real.subscription_env())
                out = json.loads(r.stdout)
            except subprocess.TimeoutExpired as e:
                out = {"is_error": True, "result": str(e)[:200]}
            except ValueError:
                out = {"is_error": True, "result": (r.stderr or r.stdout)[-200:]}
            if not (out.get("is_error") or str(out.get("result", "")).startswith("API Error")):
                CALLS["n"] += 1
                u = out.get("usage") or {}
                print(f"  shim cost {out.get('total_cost_usd')} ms {out.get('duration_ms')} "
                      f"in {u.get('input_tokens', 0)} cache_read {u.get('cache_read_input_tokens', 0)} "
                      f"cache_write {u.get('cache_creation_input_tokens', 0)} out {u.get('output_tokens', 0)}",
                      file=sys.stderr, flush=True)
                return out.get("result") or ""
            print(f"  shim retry {attempt + 1}: {str(out.get('result'))[:100]}",
                  file=sys.stderr, flush=True)
            # A rate limit answered again at once is the same rate limit.
            time.sleep(30 * (attempt + 1))
    CALLS["failed"] += 1
    raise RuntimeError("claude -p kept failing")


# Long enough for most batches to answer inside the daemon's own wait, so
# the job is not deferred for five minutes over work that took one.
WAIT = 150


def start_or_collect(prompt):
    """The answer, waiting a while for it; None if it is still not ready."""
    key = hashlib.sha256(prompt.encode()).hexdigest()
    with SLOTS:
        slot = PENDING.get(key)
        if slot is None:
            slot = PENDING[key] = {"ready": threading.Event(), "text": None,
                                   "error": None, "served": 0, "since": time.time()}

            def run():
                try:
                    slot["text"] = ask(prompt)
                except Exception as e:  # noqa: BLE001
                    slot["error"] = str(e)
                slot["ready"].set()

            threading.Thread(target=run, daemon=True).start()
    if not slot["ready"].wait(WAIT):
        # An hour on, the next ask for the same batch starts again. Known limit:
        # one nobody comes back for holds its answer for the life of the process.
        if time.time() - slot["since"] > 3600:
            with SLOTS:
                PENDING.pop(key, None)
        return None
    # Kept for a couple more serves, then forgotten: a job makes several calls
    # and retries them together, so throwing the answer away after one would
    # pay `claude -p` again for work already done — while an answer the daemon
    # cannot read must eventually be replaced rather than served forever.
    with SLOTS:
        slot["served"] += 1
        # Three serves cover a job's extract, reports and relate calls; past
        # that, or an hour on, the answer is nobody's and only costs memory.
        if slot["served"] >= 3 or slot["error"] or time.time() - slot["since"] > 3600:
            PENDING.pop(key, None)
    if slot["error"]:
        raise RuntimeError(slot["error"])
    return slot["text"]


def only_json(text):
    """The JSON the daemon asked for, without the sentence `claude -p` likes
    to put around it. A batch answered with prose is parked as unreadable, so
    a few candidate spans are tried and the first one that parses wins."""
    bodies = re.findall(r"```(?:json)?\s*(.+?)```", text, re.S)[::-1] + [text]
    for body in bodies:
        # Every pair of brackets in turn, longest first: the model's sentence
        # before the JSON often holds a brace, and its sentence after often
        # holds the closing one.
        for opening, closing in (("{", "}"), ("[", "]")):
            # A few candidates from each end, not every brace in the body: a
            # reply that parses does so on the first pair, and one that never
            # parses must fail in milliseconds rather than minutes — the
            # daemon is waiting on this request.
            starts = [i for i, c in enumerate(body) if c == opening][:8]
            ends = [i for i, c in enumerate(body) if c == closing][-8:][::-1]
            for start in starts:
                for end in ends:
                    if end <= start:
                        break
                    span = body[start:end + 1]
                    try:
                        json.loads(span)
                    except ValueError:
                        continue
                    return span
    return text


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        self.replied = False
        try:
            self.answer()
        except Exception as e:  # noqa: BLE001 — a dropped connection reads as an outage
            if not self.replied:
                self.fail(str(e))

    def fail(self, message):
        self.replied = True
        body = json.dumps({"error": {"message": message}}).encode()
        self.send_response(503)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def answer(self):
        if not self.path.endswith("/chat/completions"):
            # Only the one endpoint: an embeddings call answered with prose
            # would spend `claude -p` on vectors nobody can read.
            self.send_response(404)
            self.send_header("content-length", "0")
            self.end_headers()
            return
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        parts = [m.get("content") or "" for m in body.get("messages", [])
                 if isinstance(m.get("content"), str)]
        schema = (body.get("response_format") or {}).get("json_schema")
        if schema:
            parts.append("Answer with JSON matching this schema, and nothing else "
                         "— no prose, no code fences:\n" + json.dumps(schema.get("schema", schema)))
        try:
            text = start_or_collect("\n\n".join(p for p in parts if p))
        except Exception as e:  # noqa: BLE001 — answered as a provider would
            self.fail(str(e))
            return
        if text is None:
            # 503: the daemon puts the job back without spending an attempt.
            self.send_response(503)
            self.send_header("content-length", "0")
            self.end_headers()
            return
        payload = {"choices": [{"message": {"role": "assistant", "content": only_json(text)}}],
                   "usage": {}}
        data = json.dumps(payload).encode()
        self.replied = True
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
        print(f"  shim call {CALLS['n']}: {len(text)} chars out", file=sys.stderr, flush=True)

    def log_message(self, *_):
        pass


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=5762)
    ap.add_argument("--model", default="sonnet")
    ap.add_argument("--cwd", required=True)
    ARGS = ap.parse_args()
    ThreadingHTTPServer(("127.0.0.1", ARGS.port), Handler).serve_forever()
