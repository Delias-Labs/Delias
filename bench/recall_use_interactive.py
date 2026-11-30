"""Interactive Claude Code sessions for recall_use.py (`--interactive`).

Skills served over MCP reach only an interactive session, so this runs `claude`
in a tmux pane on a private socket instead of `claude -p`. The prompt is typed
once the MCP server is connected (`ready()`): given as the initial prompt it
raced the connection and the first turn had no delias tools or skill. A Stop hook touches <markers>/<session id>, and the session
is ended with /exit once the marker appears. The workspace-trust screen is
accepted; any other dialog makes the run "blocked" rather than a hang. The
transcript (~/.claude/projects/*/<sid>.jsonl) is parsed for the tool calls and
the final answer; the cost is Claude Code's own figure, which it writes to
~/.claude.json under the project's path when the session exits.
"""
import glob, json, os, shlex, subprocess, time

SOCKET = "delias-recall-use"
SKILL_TOOLS = {"Skill", "ReadMcpResourceTool", "ListMcpResourcesTool"}


def tmux(*args, check=False):
    return subprocess.run(["tmux", "-L", SOCKET, *args], capture_output=True, text=True, check=check)


def pane():
    return tmux("capture-pane", "-p", "-t", "run").stdout


def alive():
    return tmux("has-session", "-t", "run").returncode == 0


def marker_hook(path, markers):
    """A Stop hook command that touches <markers>/<session_id>."""
    with open(path, "w") as f:
        f.write("#!/bin/sh\nexec python3 -I -c 'import json,sys,pathlib; "
                f"pathlib.Path({json.dumps(markers)}, json.load(sys.stdin)[\"session_id\"]).touch()'\n")
    os.chmod(path, 0o755)
    return path


def allow_skill_hook(path):
    """A PreToolUse hook that approves the call it is matched to."""
    with open(path, "w") as f:
        f.write("#!/bin/sh\ncat >/dev/null\necho '{\"hookSpecificOutput\": {\"hookEventName\": \"PreToolUse\", "
                "\"permissionDecision\": \"allow\"}}'\n")
    os.chmod(path, 0o755)
    return path


def transcript_path(sid):
    assert len(sid) == 36, sid
    found = glob.glob(os.path.join(os.path.expanduser("~/.claude/projects"), "*", f"{sid}.jsonl"))
    return found[0] if found else None


def run(prompt, sid, argv_tail, project, env, tmp, markers, ready, timeout=300):
    """One session; returns {"status": done|blocked|timeout|exited|no-mcp, "pane": last screen}."""
    tmux("kill-session", "-t", "run")
    launcher = os.path.join(tmp, "launch.sh")
    # Nothing that ties the session to the Claude Code or terminal app this was launched from.
    env = {k: v for k, v in env.items() if not k.startswith(("CLAUDE", "CMUX", "AI_AGENT", "TMUX"))}
    pairs = " ".join(shlex.quote(f"{k}={v}") for k, v in {**env, "TERM": "xterm-256color"}.items())
    argv = ["claude", "--session-id", sid, *argv_tail]
    with open(launcher, "w") as f:
        f.write(f"#!/bin/sh\nexec env -i {pairs} {' '.join(shlex.quote(a) for a in argv)}\n")
    os.chmod(launcher, 0o755)
    tmux("new-session", "-d", "-s", "run", "-x", "220", "-y", "60", "-c", project, launcher, check=True)
    marker = os.path.join(markers, sid)
    status, screen, deadline = "timeout", "", time.time() + timeout
    typed, mcp_deadline = False, time.time() + 60
    while time.time() < deadline:
        time.sleep(1)
        if os.path.exists(marker):
            status = "done"
            break
        if not alive():
            status = "exited"
            break
        screen = pane()
        if "trust this folder" in screen:
            chosen = next((l for l in screen.splitlines() if "❯" in l), "")
            if "trust" not in chosen:
                tmux("send-keys", "-t", "run", "Down")
                time.sleep(0.3)
            tmux("send-keys", "-t", "run", "Enter")
            time.sleep(1)
        elif "❯ 1." in screen:  # a numbered dialog the run cannot answer (permission and the like)
            status = "blocked"
            break
        elif not typed and ready():
            time.sleep(2)  # the client registers tools and skills after listing them
            tmux("send-keys", "-t", "run", "-l", prompt)
            time.sleep(0.5)
            tmux("send-keys", "-t", "run", "Enter")
            typed = True
        elif not typed and time.time() > mcp_deadline:
            status = "no-mcp"
            break
    if alive():
        screen = pane() or screen
    if status == "done":
        time.sleep(2)  # let the last transcript lines land
        tmux("send-keys", "-t", "run", "-l", "/exit")
        time.sleep(0.5)
        tmux("send-keys", "-t", "run", "Enter")
        for _ in range(20):
            if not alive():
                break
            time.sleep(0.5)
    tmux("kill-session", "-t", "run")
    return {"status": status, "pane": screen}


def parse_transcript(path):
    row = {"recall_calls": 0, "list_calls": 0, "skill_calls": 0, "other_tools": [], "answer": "",
           "input_tokens": 0, "cache_read_tokens": 0, "cache_creation_tokens": 0, "output_tokens": 0}
    if not path:
        return row
    seen, texts = set(), []
    for line in open(path):
        try:
            ev = json.loads(line)
        except ValueError:
            continue
        msg = ev.get("message") or {}
        if ev.get("type") == "user" and any(isinstance(c, dict) and c.get("type") == "tool_result"
                                            for c in msg.get("content") or []):
            texts = []  # the final answer is what comes after the last tool result
        if ev.get("type") != "assistant":
            continue
        if msg.get("id") not in seen:
            seen.add(msg.get("id"))
            u = msg.get("usage") or {}
            row["input_tokens"] += u.get("input_tokens", 0)
            row["cache_read_tokens"] += u.get("cache_read_input_tokens", 0)
            row["cache_creation_tokens"] += u.get("cache_creation_input_tokens", 0)
            row["output_tokens"] += u.get("output_tokens", 0)
        for c in msg.get("content") or []:
            if c.get("type") == "text":
                texts.append(c["text"])
            elif c.get("type") == "tool_use":
                name = c.get("name", "")
                if name == "mcp__delias__recall":
                    row["recall_calls"] += 1
                elif name == "mcp__delias__list":
                    row["list_calls"] += 1
                else:
                    row["other_tools"].append(name if name not in SKILL_TOOLS else f"{name}:{json.dumps(c.get('input'))}")
                    row["skill_calls"] += name in SKILL_TOOLS
    row["answer"] = "\n".join(texts)
    return row


def last_cost(project, sid):
    """Claude Code's own cost for the session, if it wrote it on exit."""
    try:
        p = json.load(open(os.path.expanduser("~/.claude.json"))).get("projects", {}).get(project, {})
    except (OSError, ValueError):
        return None
    return p.get("lastCost") if p.get("lastSessionId") == sid else None


def forget_transcript(sid):
    """Remove only <sid>.jsonl (and a <sid>/ folder beside it) that this run created."""
    path = transcript_path(sid)
    if path:
        os.remove(path)
        extra = path[:-len(".jsonl")]
        if os.path.basename(extra) == sid and os.path.isdir(extra):
            subprocess.run(["rm", "-r", extra])
