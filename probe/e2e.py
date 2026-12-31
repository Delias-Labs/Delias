"""A user's machine from end to end: the installer, then the real Claude Code and
the real Codex with a made-up model server, in a home folder with a space.

    python e2e.py <program> <empty folder> [agent ...]

Every check prints one line; the exit code is the number of failures.
"""
import base64, hashlib, http.server, json, os, pathlib, re, shutil, socket, subprocess, sys, tarfile, threading, time, urllib.request

WINDOWS = os.name == "nt"
program, work = pathlib.Path(sys.argv[1]).resolve(), pathlib.Path(sys.argv[2]).resolve()
agents = sys.argv[3:] or ["claude", "codex"]
repo = pathlib.Path(__file__).resolve().parent.parent
home = work / ("Jane Doe" if WINDOWS else "jane")
app, served = home / "app", work / "served"
for d in (home / ".claude", home / ".codex", app, served):
    d.mkdir(parents=True, exist_ok=True)
PORT, failed, asked = 5793, [], []


def check(name, ok, more=""):
    print(("ok    " if ok else "FAIL  ") + name + ("" if ok else f"\n      {str(more)[-1500:]}"), flush=True)
    if not ok:
        failed.append(name)


class Server(http.server.BaseHTTPRequestHandler):
    """The release, and a model that calls `remember` when told to and else says ok."""
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def reply(self, body, kind="application/json", code=200):
        self.send_response(code)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_HEAD(self):
        self.reply(b"")

    def do_GET(self):
        # In full, when this is asked as a proxy, and one with a password.
        login = "Basic " + base64.b64encode("Jane:p@ss:1".encode()).decode()
        if self.path.startswith("http://closed.test/") and self.headers.get("Proxy-Authorization") != login:
            self.send_response(407)
            self.send_header("Proxy-Authenticate", 'Basic realm="x"')
            self.send_header("Content-Length", "0")
            return self.end_headers()
        file = served / urllib.parse.urlsplit(self.path).path.lstrip("/")
        if file.is_file():
            return self.reply(file.read_bytes(), "text/plain; charset=utf-8" if file.suffix == ".ps1" else "application/octet-stream")
        ollama = self.server.server_port == 11434
        self.reply(b'{"data": [{"id": "qwen"}], "models": [{"model": "qwen"}]}' if ollama else b'{"data": [], "models": []}')

    def do_POST(self):
        text = self.rfile.read(int(self.headers.get("Content-Length") or 0)).decode("utf-8", "replace")
        try:
            body = json.loads(text)
        except ValueError:
            return self.reply(b"{}")
        asked.append((self.path, body))
        note = {"content": "Releases of the größe app go out on Fridays", "subject": "releases", "type": "semantic"}
        if self.path.startswith("/v1/messages") and "count_tokens" not in self.path:
            last = json.dumps(body["messages"])
            tools = [t.get("name") for t in body.get("tools", [])]
            tool = next((t for t in tools if t and "delias" in t and "remember" in t), None)
            use = tool and "REMEMBER" in last and "tool_result" not in last
            block = {"type": "tool_use", "id": f"toolu_{len(asked)}", "name": tool, "input": {}} if use else {"type": "text", "text": ""}
            delta = {"type": "input_json_delta", "partial_json": json.dumps(note)} if use else {"type": "text_delta", "text": "ok"}
            stop = "tool_use" if use else "end_turn"
            message = {"id": f"msg_{len(asked)}", "type": "message", "role": "assistant", "model": body.get("model"), "content": [], "stop_reason": None, "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 1}}
            if not body.get("stream"):
                return self.reply(json.dumps({**message, "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn"}).encode())
            events = [
                {"type": "message_start", "message": message}, {"type": "content_block_start", "index": 0, "content_block": block},
                {"type": "content_block_delta", "index": 0, "delta": delta}, {"type": "content_block_stop", "index": 0},
                {"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": None}, "usage": {"output_tokens": 1}}, {"type": "message_stop"},
            ]
        elif "/responses" in self.path:
            flat = [(t.get("name"), None) for t in body.get("tools", [])] + [(u.get("name"), t.get("name")) for t in body.get("tools", []) for u in t.get("tools", [])]
            tool = next((t for t in flat if t[0] and "remember" in t[0]), None)
            last = json.dumps(body.get("input", []))
            done = any(i.get("type") == "function_call_output" for i in body.get("input", []))
            if tool and "REMEMBER" in last and not done:
                item = {"type": "function_call", "id": f"fc_{len(asked)}", "call_id": f"call_{len(asked)}", "name": tool[0], "arguments": json.dumps(note)}
                if tool[1]:
                    item["namespace"] = tool[1]
            else:
                item = {"type": "message", "role": "assistant", "id": f"m_{len(asked)}", "content": [{"type": "output_text", "text": "ok"}]}
            events = [
                {"type": "response.created", "response": {"id": f"r_{len(asked)}"}}, {"type": "response.output_item.done", "output_index": 0, "item": item},
                {"type": "response.completed", "response": {"id": f"r_{len(asked)}", "usage": {"input_tokens": 1, "input_tokens_details": None, "output_tokens": 1, "output_tokens_details": None, "total_tokens": 2}}},
            ]
        else:
            return self.reply(b'{"input_tokens": 1}')
        self.reply("".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events).encode(), "text/event-stream")


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Server)
server.handle_error = lambda *_: None  # a client that hangs up
threading.Thread(target=server.serve_forever, daemon=True).start()
site = f"http://127.0.0.1:{server.server_port}"

env = {k: v for k, v in os.environ.items() if not re.match(r"DELIAS_|CLAUDE|ANTHROPIC_|OPENAI_|CODEX_|GEMINI|GOOGLE_API", k)}
env |= {
    # Codex on Windows asks the system for the home folder, not the environment.
    "HOME": str(home), "USERPROFILE": str(home), "CODEX_HOME": str(home / ".codex"), "DELIAS_PORT": str(PORT), "DELIAS_BASE_URL": site,
    "DELIAS_MODEL_URL": "", "DELIAS_UPDATE_URL": "", "DELIAS_LOCAL_URL": "", "DELIAS_CLAUDE": "",
    "ANTHROPIC_BASE_URL": site, "ANTHROPIC_AUTH_TOKEN": "made-up", "ENABLE_TOOL_SEARCH": "false", "FAKE_KEY": "made-up",
    "DISABLE_AUTOUPDATER": "1", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
}
if WINDOWS:
    env |= {"HOMEDRIVE": home.drive, "HOMEPATH": str(home)[2:]}
else:
    env["DELIAS_KEY_FILE"] = str(work / "key")
exe = home / ".local" / "bin" / ("delias.exe" if WINDOWS else "delias")


def run(*args, cwd=app, timeout=120, more={}):
    """Into a file: a pipe would wait for whoever else holds it, and hide a start that hangs."""
    begun, log = time.time(), work / f"out-{time.time_ns()}.txt"
    with open(log, "wb") as out:
        ran = subprocess.Popen([str(a) for a in args], cwd=cwd, env=env | more, stdin=subprocess.DEVNULL, stdout=out, stderr=out)
        try:
            code = ran.wait(timeout)
        except subprocess.TimeoutExpired:
            code = "timeout"
            if WINDOWS:
                subprocess.run(["taskkill", "/T", "/F", "/PID", str(ran.pid)], capture_output=True)
            else:
                ran.kill()
            ran.wait()
    return code, log.read_bytes().decode("utf-8", "replace"), time.time() - begun


def health():
    try:
        with urllib.request.urlopen(f"http://127.0.0.1:{PORT}/api/health", timeout=3) as r:
            return json.load(r)
    except OSError:
        return None


def stays():
    """A daemon that the end of an agent does not take along, within ten seconds."""
    for _ in range(100):
        said = health()
        if said and said["ends_with_agent"] is False:
            return True
        time.sleep(0.1)


# --- the installer, on a machine without Delias and then over one that runs
asset = "delias-x86_64-pc-windows-msvc.tar.gz"
with tarfile.open(served / asset, "w:gz") as t:
    t.add(program, "delias.exe")
(served / f"{asset}.sha256").write_text(hashlib.sha256((served / asset).read_bytes()).hexdigest() + f"  {asset}\n")
shutil.copy(repo / "install.ps1", served)
if WINDOWS:
    for shell in ("powershell", "pwsh"):
        code, out, took = run(shell, "-NoProfile", "-Command", f"irm {site}/install.ps1 | iex", timeout=300)
        print(out)
        check(f"installed through {shell} in {took:.0f} s", code == 0 and exe.is_file() and "checksum ok" in out, (code, out))
        check("the daemon runs after the install", health(), run(exe, "status")[1])
    # A shell that adds the folder for itself alone does not put it on PATH for good.
    import winreg

    def lasting(new=None):
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, "Environment", 0, winreg.KEY_ALL_ACCESS) as own:
            if new is not None:
                winreg.SetValueEx(own, "Path", 0, winreg.REG_EXPAND_SZ, new)
            return winreg.QueryValueEx(own, "Path")[0]

    folder, before = str(exe.parent), lasting()
    check("the installer put its folder on PATH", folder in before.split(";"), before)
    check("and once only", before.split(";").count(folder) == 1, before)
    without = ";".join(part for part in before.split(";") if part != folder)
    lasting(without)
    again = ("powershell", "-NoProfile", "-Command", f"irm {site}/install.ps1 | iex")
    code, out, took = run(*again, timeout=300)
    check("what the user has taken out of PATH stays out", code == 0 and "is not on your PATH" in out and lasting() == without, (code, out, lasting()))
    for theirs in (str(home / "their own"), "relative"):
        code, out, took = run(*again, timeout=300, more={"DELIAS_BIN_DIR": theirs, "DELIAS_SKIP_INSTALL": "1"})
        check(f"a folder the user chose is not put on PATH: {theirs}", code == 0 and "is not on your PATH" in out and lasting() == without, (code, out, lasting()))
    # The same folder, written another way than PATH has it.
    chosen = home / "tools [x]"
    lasting(f"{chosen}\\;{without}")
    slashed = str(chosen).replace("\\", "/") + "/"
    # Each install puts the one before aside, and takes away what the last one put there.
    for time_, aside in (("first", 0), ("second", 1), ("third", 1)):
        code, out, took = run(*again, timeout=300, more={"DELIAS_BIN_DIR": slashed, "DELIAS_SKIP_INSTALL": "1"})
        there = sorted(os.listdir(chosen)) if chosen.is_dir() else []
        check(f"a folder with brackets and slashes is taken as it is, {time_} time", code == 0 and "is not on your PATH" not in out and there[:1] == ["delias.exe"] and len(there) == 1 + aside, (code, out, there))
    lasting(without)
    # The user's name in letters that Windows here is not set to.
    letters = home / "größe 名前"
    letters.mkdir()
    code, out, took = run(*again, timeout=300, more={"TEMP": str(letters), "TMP": str(letters), "DELIAS_SKIP_INSTALL": "1"})
    check("a user's name in any letters", code == 0 and "installed delias" in out and not list(letters.glob("delias-*")), (code, out, os.listdir(letters)))
    aside = exe.with_name("aside.exe")
    exe.rename(aside)
    # A first install that is cut short before the program is in place: a folder stands where it goes.
    blocked = pathlib.Path(f"{exe}.new")
    blocked.mkdir()
    (blocked / "delias.exe").mkdir()
    code, out, took = run(*again, timeout=300)
    check("a first install that is cut short has PATH done before the program", code != 0 and not exe.exists() and folder in lasting().split(";"), (code, out, os.listdir(exe.parent), lasting()))
    blocked.rename(work / "blocked")
    lasting(without)
    code, out, took = run(*again, timeout=300, more={"PATH": folder + ";" + env.get("PATH", env.get("Path", ""))})
    check("a first install adds it where only the shell has it", code == 0 and folder in lasting().split(";"), (code, out, lasting()))
    # And `delias` works at once in the terminal that ran it.
    code, out, took = run("powershell", "-NoProfile", "-Command", f"irm {site}/install.ps1 | iex; '=='; delias --version; (Get-Location).Path", timeout=300)
    last = out.split("==")[-1]
    check("the command works in the terminal that installed it", code == 0 and "delias 0." in last and str(app) in last, (code, out))
    # A company's proxy, named to programs and not to Windows.
    code, out, took = run(*again, timeout=300, more={"HTTPS_PROXY": site, "DELIAS_BASE_URL": "http://releases.test", "DELIAS_SKIP_INSTALL": "1"})
    check("installed through the proxy that HTTPS_PROXY names", code == 0 and "checksum ok" in out, (code, out))
    for name, login, right in (("with", "Jane:p%40ss%3A1@", True), ("not without", "", False)):
        code, out, took = run(*again, timeout=300, more={"HTTPS_PROXY": site.replace("://", "://" + login), "DELIAS_BASE_URL": "http://closed.test", "DELIAS_SKIP_INSTALL": "1"})
        check(f"installed {name} the password that a proxy asks for", (code == 0 and "checksum ok" in out) == right, (code, out))
    # curl in Git Bash, and npx: both end in the same installer.
    (work / "install.sh").write_bytes((repo / "install.sh").read_bytes().replace(b"https://raw.githubusercontent.com/$REPO/main", site.encode()))
    code, out, took = run(r"C:\Program Files\Git\bin\sh.exe", work / "install.sh", timeout=300)
    check(f"installed through Git Bash in {took:.0f} s", code == 0 and "checksum ok" in out, (code, out))
    package = work / "package"
    shutil.copytree(repo / "npm", package)
    shutil.copy(repo / "install.ps1", package)
    script = package / "delias.js"
    script.write_text(script.read_text(encoding="utf-8").replace("DELIAS_BASE_URL: undefined,", ""), encoding="utf-8")
    code, out, took = run(shutil.which("node"), script, "--version", timeout=300, more={"DELIAS_BIN_DIR": str(home / "from npm")})
    check(f"installed through npm's launcher in {took:.0f} s", code == 0 and "checksum ok" in out and (home / "from npm" / "delias.exe").is_file(), (code, out))
    code, out, took = run("pwsh", "-NoProfile", "-Command", f"& '{shutil.which('node')}' '{script}' --version", timeout=300, more={"DELIAS_BIN_DIR": str(home / "from pwsh")})
    check(f"installed through npm's launcher in PowerShell 7 in {took:.0f} s", code == 0 and "checksum ok" in out, (code, out))
    old, good = exe.read_bytes(), {n: (served / n).read_bytes() for n in (asset, f"{asset}.sha256")}
    install = ("powershell", "-NoProfile", "-Command", f"irm {site}/install.ps1 | iex")
    # Someone opens the new program the moment it appears, and so it cannot be renamed.
    new, held, stop = pathlib.Path(f"{exe}.new"), [], threading.Event()

    def hold():
        while not held and not stop.is_set():
            try:
                held.append(open(new, "rb"))
            except OSError:
                pass

    holder = threading.Thread(target=hold)
    holder.start()
    code, out, _ = run(*install)
    stop.set()
    holder.join()
    check("a new program that cannot be put in place leaves the old one", held and code != 0 and exe.is_file() and exe.read_bytes() == old, (held, code, out, os.listdir(exe.parent)))
    [h.close() for h in held]
    # As one that Windows refuses to run.
    (work / "bad.exe").write_bytes(b"MZ not a program")
    with tarfile.open(served / asset, "w:gz") as t:
        t.add(work / "bad.exe", "delias.exe")
    (served / f"{asset}.sha256").write_text(hashlib.sha256((served / asset).read_bytes()).hexdigest())
    code, out, _ = run(*install)
    check("a new program that does not run leaves the old one", code != 0 and exe.read_bytes() == old and "installed delias" not in out, (code, out))
    print(out)
    for n, body in good.items():
        (served / n).write_bytes(body)
    code, out, _ = run(*install)
    check("and the next install is a whole one", code == 0 and not new.exists(), (code, out, os.listdir(exe.parent)))
    (served / f"{asset}.sha256").write_text("0" * 64)
    code, out, _ = run("powershell", "-NoProfile", "-Command", f"irm {site}/install.ps1 | iex")
    check("a wrong checksum installs nothing", code != 0 and "checksum mismatch" in out and exe.is_file(), out)
else:
    exe.parent.mkdir(parents=True)
    shutil.copy(program, exe)
    check("installed", run(exe, "install")[0] == 0)
code, out, _ = run(exe, "doctor")
print(out)
key = list((home / ".config" / "delias" / "keys").glob("*")) if WINDOWS else [work / "key"]
check("the store's key is in the home folder", len(key) == 1 and key[0].is_file(), key)

# The agent's MCP server starts the daemon, and must leave the agent's pipes to end with itself.
run(exe, "daemon", "stop")
hello = {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "check", "version": "1"}}}
server = subprocess.Popen([str(exe), "mcp"], cwd=app, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
begun, said = time.time(), []
server.stdin.write(json.dumps(hello).encode() + b"\n")
server.stdin.flush()
first = server.stdout.readline()
check(f"the MCP server answers with no daemon there, {time.time() - begun:.1f} s", b'"id":1' in first, first)
for _ in range(100):
    if health():
        break
    time.sleep(0.1)
check(f"and the daemon is up, {time.time() - begun:.1f} s", health())
begun = time.time()
reader = threading.Thread(target=lambda: said.append(server.communicate()), daemon=True)
reader.start()
reader.join(20)
check(f"its pipes end with it, {time.time() - begun:.1f} s", said, server.poll())
time.sleep(1)
check("the daemon goes on", health())

# --- the agents
(home / ".claude.json").write_text(json.dumps(json.loads((home / ".claude.json").read_text()) | {"hasCompletedOnboarding": True}))
config = home / ".codex" / "config.toml"
config.write_text(f'''model = "made-up"
model_provider = "made-up"
[model_providers.made-up]
name = "made-up"
base_url = "{site}/v1"
env_key = "FAKE_KEY"
wire_api = "responses"
''' + (config.read_text() if config.exists() else ""))
TELL = {
    "claude": ["claude", "-p", "--model", "claude-sonnet-5-6", "--allowedTools", "mcp__delias", "--"],
    "codex": ["codex", "exec", "--dangerously-bypass-hook-trust", "--skip-git-repo-check", "--dangerously-bypass-approvals-and-sandbox"],
}
for agent in agents:
    name = shutil.which(agent) or agent
    if WINDOWS and name.lower().endswith(".cmd"):
        script = pathlib.Path(name).parent / "node_modules"
        found = [*script.glob("@anthropic-ai/claude-code/bin/claude.exe")] if agent == "claude" else []
        name = str(found[0]) if found else name
    tell = [name, *TELL[agent][1:]]
    print(f"--- {agent}: {run(name, '--version')[1].strip()}", flush=True)
    code, out, took = run(*tell, f"REMEMBER for {agent} when the größe app is released", timeout=180)
    check(f"{agent} answers with Delias's hooks and tools in place, {took:.0f} s", code == 0, (code, out))
    code, out, _ = run(exe, "search", "größe")
    check(f"{agent} saved a note through the MCP server", "Fridays" in out, out)
    before = len(asked)
    question = "On which day do releases of the größe app go out?"
    code, out, took = run(*tell, question, timeout=180)
    sent = json.dumps([b for _, b in asked[before:]], ensure_ascii=False)
    check(f"the next {agent} session is given the note, letter for letter, {took:.0f} s", code == 0 and "Releases of the größe app go out on Fridays" in sent, (code, out, sent[-900:]))
    # One that its MCP server started gives way once the agent has answered.
    check(f"{agent} leaves a daemon that does not end with it", stays(), health())
    # Without a daemon the agent starts it, and must neither wait for its end nor take it along.
    run(exe, "daemon", "stop")
    check("the daemon stops", not health())
    code, out, took = run(*tell, question, timeout=180)
    check(f"{agent} goes on without a daemon, {took:.0f} s", code == 0 and took < 60, (code, out))
    time.sleep(3)
    check(f"the daemon that {agent} started outlives it", stays(), (home / ".delias" / "deliasd.log").read_text(encoding="utf-8", errors="replace")[-900:])
    status = json.loads(re.search(r"\{.*\}", run(exe, "status")[1], re.S)[0])
    print("      " + json.dumps(status)[:600])
# A model on this machine is found by itself, where Ollama listens by default.
if WINDOWS:
    for name in ("localhost", "127.0.0.1"):
        begun = time.time()
        try:
            socket.create_connection((name, 11434), 10)
        except OSError as e:
            print(f"      a closed port at {name}: {type(e).__name__} after {time.time() - begun:.2f} s")
    ollama = http.server.ThreadingHTTPServer(("127.0.0.1", 11434), Server)
    ollama.handle_error = lambda *_: None
    threading.Thread(target=ollama.serve_forever, daemon=True).start()
    run(exe, "daemon", "stop")
    del env["DELIAS_LOCAL_URL"]
    code, out, _ = run(exe, "setup")
    check("a local model is found", "ollama (qwen)" in run(exe, "status")[1], out[-900:] + run(exe, "status")[1])
if WINDOWS:
    # What the setup skill has an agent run, in each shell it may have.
    bash = r"C:\Program Files\Git\bin\bash.exe"
    for shell in (["powershell", "-NoProfile", "-Command"], ["pwsh", "-NoProfile", "-Command"], [bash, "-c"]):
        name = pathlib.Path(shell[0]).stem
        look = "grep" if name == "bash" else "Select-String"
        code, out, _ = run(*shell, f"~/.local/bin/delias status | {look} daemon:; ~/.local/bin/delias status | {look} '\"history\"'")
        out = re.sub(r"\x1b\[\d*m", "", out)  # PowerShell 7 colours what it found.
        check(f"the skill's status in {name}", "running on" in out and '"history": ' in out and len(out.split("\n")) < 12, (code, out))
        code, out, _ = run(*shell, "~/.local/bin/delias doctor")
        check(f"the skill's doctor in {name}", "hooks" in out, (code, out))
# A copy made with `>` and read back on another machine.
for shell in ("powershell", "pwsh") if WINDOWS else ("sh",):
    file, there = work / f"{shell}.json", work / f"from-{shell}"
    there.mkdir()
    begin = ("-NoProfile", "-Command", "& ") if WINDOWS else ("-c", "")
    made = run(shell, *begin[:-1], f"{begin[-1]}'{exe}' export > '{file}'")
    print(f"      {shell} begins its file with {file.read_bytes()[:4]}")
    more = {"DELIAS_HOME": str(there), "DELIAS_KEY_FILE": str(work / f"key-{shell}")}
    said = [made, run(exe, "import", file, more=more), run(exe, "export", "-o", there / "all.json", more=more), run(exe, "export", "-o", work / "all.json")]
    here, back = ({m["content"] for m in json.loads(f.read_text(encoding="utf-8"))["memories"]} for f in (work / "all.json", there / "all.json"))
    check(f"a copy made with > in {shell} holds every letter", here == back and "größe" in str(here), (said, here, back))
code, out, _ = run(exe, "list", "--all")
print(out)
# How the agents themselves write the folder in what they record.
for agent, where in (("claude", home / ".claude" / "projects"), ("codex", home / ".codex" / "sessions")):
    lines = [line for f in where.rglob("*.jsonl") for line in f.read_text(encoding="utf-8").splitlines()]
    named = {m for line in lines for m in re.findall(r'"cwd":\s*("(?:[^"\\]|\\.)*")', line)}
    named = {json.loads(n) for n in named}
    print(f"      {agent} writes its folder as {named}, in {len(lines)} lines")
    check(f"{agent} writes the folder as people do", named and all(n.startswith(str(work)[:3]) for n in named), named)
check("the project is the folder as people write it", str(app) in run(exe, "export")[1].replace("\\\\", "\\"), out)
run(exe, "daemon", "stop")
print(f"\n{len(failed)} failed: {failed}")
sys.exit(len(failed))
