#!/usr/bin/env python3
"""A stdio MCP proxy that serves one memory skill in front of the real `delias mcp`.

    python3 -I bench/skill_proxy.py /path/to/delias mcp [args...]

Claude Code serves skills over MCP only to a server that speaks revision
2026-07-28 (it opens with `server/discover`). Rather than merge its own skill
capability into delias's discover answer, the proxy shakes hands with delias
itself over the older revision (`initialize`, which is also what makes the
daemon note that an agent has the tool), answers `server/discover`
with delias's own capabilities and instructions plus `resources` and the skills
extension, and then forwards every line both ways. It answers `skills/list`,
`skills/get`, `resources/read` of its skill and, when delias has no resources,
`resources/list` / `resources/templates/list` itself, and stamps what the new
revision asks of a result (`resultType`, and `ttlMs`/`cacheScope` on lists).
Tools, hooks and everything else are the product's.

SKILL_PROXY_LOG names a file that gets one line per method seen. With
SKILL_PROXY_OFF=1 the proxy only forwards and logs, exactly as plain `delias mcp`:
the control arm, which needs
the log to know when the server is connected.
"""
import hashlib, json, os, subprocess, sys, threading

SKILL = """---
name: memory
description: Before you decide anything about this project's conventions, tools, dependencies, configuration, release or process, look up what was already settled with the delias recall tool.
---

# Look it up before you decide

This project's decisions live in Delias memory, not in the code or the docs.
Call `recall` (delias MCP server) before you:

- pick a library, crate, tool or service, or add a dependency;
- follow a convention: code style, logging, error handling, naming, commit messages;
- write config, CI, schedules, migrations or release steps;
- tell someone how to deploy, ship, review or reach production.

Query with the topic in a few words ("http client crate", "commit message style").
If a memory answers it, follow the memory over your habit and say which one you
followed. If nothing comes back, decide as usual.
"""
URI = "skill://memory/SKILL.md"
FRONT = {"name": "memory", "description": SKILL.split("description: ", 1)[1].split("\n", 1)[0]}
_RAW = SKILL.encode()
SKILL_ENTRY = {"uri": URI, "frontmatter": FRONT,
               "resources": [{"uri": URI, "digest": "sha256:" + hashlib.sha256(_RAW).hexdigest(),
                              "size": len(_RAW)}]}
LIST_KEY = {"resources/list": "resources", "resources/templates/list": "resourceTemplates"}

out_lock = threading.Lock()
log = open(os.environ["SKILL_PROXY_LOG"], "a") if os.environ.get("SKILL_PROXY_LOG") else None


def note(text):
    if log:
        log.write(f"{os.getpid()} {text}\n")
        log.flush()


def send(stream, msg):
    with out_lock:
        stream.write(json.dumps(msg) + "\n")
        stream.flush()


def reply(mid, result):
    send(sys.stdout, {"jsonrpc": "2.0", "id": mid, "result": stamp(result, True)})


def stamp(result, listing):
    result.setdefault("resultType", "complete")
    if listing:
        result.setdefault("ttlMs", 0)
        result.setdefault("cacheScope", "private")
    return result


def main():
    child = subprocess.Popen(sys.argv[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)
    pending = {}            # client request id -> method, for stamping the reply
    init_done = threading.Event()
    init_result = {}

    def from_child():
        for line in child.stdout:
            try:
                msg = json.loads(line)
            except ValueError:
                note("child non-json line")
                continue
            if msg.get("id") == "proxy-init" and "method" not in msg:
                init_result.update(msg.get("result") or {"error": msg.get("error")})
                init_done.set()
                continue
            if "method" not in msg and msg.get("id") in pending:
                meth = pending.pop(msg["id"])
                if "result" in msg:
                    stamp(msg["result"], meth.endswith("/list"))
            send(sys.stdout, msg)
        note("child closed stdout")
        os._exit(0)

    threading.Thread(target=from_child, daemon=True).start()
    has_resources = False
    for line in sys.stdin:
        try:
            msg = json.loads(line)
        except ValueError:
            continue
        meth, mid = msg.get("method"), msg.get("id")
        if meth:
            note(f"IN {meth}")
        if os.environ.get("SKILL_PROXY_OFF") == "1":
            send(child.stdin, msg)
        elif meth == "server/discover":
            meta = (msg.get("params") or {}).get("_meta") or {}
            client = meta.get("io.modelcontextprotocol/clientInfo") or {"name": "skill-proxy", "version": "0"}
            caps = meta.get("io.modelcontextprotocol/clientCapabilities") or {}
            send(child.stdin, {"jsonrpc": "2.0", "id": "proxy-init", "method": "initialize",
                               "params": {"protocolVersion": "2025-11-25", "clientInfo": client,
                                          "capabilities": {k: v for k, v in caps.items() if k != "extensions"}}})
            if not init_done.wait(15) or "error" in init_result:
                send(sys.stdout, {"jsonrpc": "2.0", "id": mid,
                                  "error": {"code": -32603, "message": f"delias initialize: {init_result}"}})
                continue
            send(child.stdin, {"jsonrpc": "2.0", "method": "notifications/initialized"})
            has_resources = "resources" in (init_result.get("capabilities") or {})
            caps = dict(init_result.get("capabilities") or {})
            caps.setdefault("resources", {})
            caps.setdefault("extensions", {})["io.modelcontextprotocol/skills"] = {}
            result = {"supportedVersions": ["2026-07-28"], "capabilities": caps,
                      "_meta": {"io.modelcontextprotocol/serverInfo": init_result.get("serverInfo")}}
            if init_result.get("instructions"):
                result["instructions"] = init_result["instructions"]
            note(f"OUT discover (delias spoke {init_result.get('protocolVersion')})")
            reply(mid, result)
        elif meth == "skills/list":
            reply(mid, {"skills": [SKILL_ENTRY]})
        elif meth == "skills/get":
            reply(mid, {"skill": SKILL_ENTRY})
        elif meth == "resources/read" and (msg.get("params") or {}).get("uri") == URI:
            note("OUT skill text")
            reply(mid, {"contents": [{"uri": URI, "mimeType": "text/markdown", "text": SKILL}]})
        elif meth in LIST_KEY and not has_resources:
            reply(mid, {LIST_KEY[meth]: []})
        else:
            if meth and mid is not None and init_done.is_set():
                pending[mid] = meth  # only a client that discovered expects the new revision's fields
            send(child.stdin, msg)
    child.stdin.close()
    child.wait()


if __name__ == "__main__":
    main()
