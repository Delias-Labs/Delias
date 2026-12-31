"""Who asks a server that a link on the local disk leads to? Run like heard.py.

    python links.py <delias.exe> <empty folder>

A link to a network address comes with a repository, so git is asked first, then
what people run in a folder, then Delias. Prints which of them connected.
"""
import itertools, json, os, pathlib, re, subprocess, sys, time, urllib.error, urllib.parse, urllib.request

exe, work = sys.argv[1], pathlib.Path(sys.argv[2]).resolve()
home = work / "home"
(home / ".claude" / "projects" / "c--x").mkdir(parents=True)
PORT, number, asked = 5796, itertools.count(2), []
env = {k: v for k, v in os.environ.items() if not k.startswith(("DELIAS_", "CLAUDE", "CODEX"))}
env |= {"HOME": str(home), "USERPROFILE": str(home), "CODEX_HOME": str(home / ".codex"), "DELIAS_HOME": str(home / ".delias"), "DELIAS_PORT": str(PORT),
        "DELIAS_KEY_FILE": str(work / "key"), "DELIAS_MODEL_URL": "", "DELIAS_UPDATE_URL": "", "DELIAS_LOCAL_URL": "", "DELIAS_CLAUDE": "",
        "HOMEDRIVE": home.drive, "HOMEPATH": str(home)[2:], "GIT_CONFIG_GLOBAL": str(work / "gitconfig")}


def run(*args, cwd=work, stdin=""):
    ran = subprocess.run([*map(str, args)], cwd=cwd, env=env, input=stdin.encode(), capture_output=True, timeout=60)
    return (ran.stdout + ran.stderr).decode("utf-8", "replace").strip()


def connected():
    time.sleep(3)
    query = "*[System[(EventID=5156)] and EventData[Data[@Name='DestPort']='445']]"
    record = subprocess.run(["wevtutil", "qe", "Security", "/q:" + query, "/f:xml"], capture_output=True, text=True, errors="replace", check=True).stdout
    return {int(n) for n in re.findall(r"'DestAddress'>10\.77\.0\.(\d+)<", record)}


def get(path, **params):
    request = urllib.request.Request(f"http://127.0.0.1:{PORT}{path}?{urllib.parse.urlencode(params)}", headers={"Origin": "https://evil.example"})
    try:
        with urllib.request.urlopen(request, timeout=60) as r:
            return f"{r.status} {r.read().decode()[:60]}"
    except urllib.error.HTTPError as e:
        return f"{e.code} {e.read().decode()[:60]}"


def folder(n):
    """A repository's folder with a link to a server, made without asking it."""
    repo = work / f"repo{n}"
    run("git", "init", "-q", repo)
    (repo / "a.txt").write_text("a")
    run("cmd", "/c", "mklink", "/D", repo / "docs", rf"\\10.77.0.{n}\share")
    return repo


def ask(name, question):
    asked.append((name, next(number), question))


def ask_folder(name, question):
    """The folder is made before anything is asked, and looked at once then."""
    n = next(number)
    asked.append((name, n, lambda _, repo=folder(n): question(repo)))


def clone(n, *how):
    origin = work / f"origin{n}"
    run("git", "init", "-q", "-b", "main", origin)
    blob = run("git", "hash-object", "-w", "--stdin", cwd=origin, stdin=f"//10.77.0.{n}/share")
    run("git", "update-index", "--add", "--cacheinfo", f"120000,{blob},docs", cwd=origin)
    run("git", "-c", "user.name=a", "-c", "user.email=a@example.com", "commit", "-qm", "a link", cwd=origin)
    said = run("git", *how, "clone", "-q", origin, work / f"clone{n}")
    made = work / f"clone{n}" / "docs"
    return said, "a link" if os.path.islink(made) else "a file" if os.path.lexists(made) else "nothing"


print(run("git", "--version"), run(exe, "daemon", "start"))
ask("git clone, as it is set up here", lambda n: clone(n))
ask("git clone with core.symlinks=true", lambda n: clone(n, "-c", "core.symlinks=true"))
ask_folder("nobody: the link is only there", lambda repo: "")
ask_folder("git status", lambda repo: run("git", "status", "--short", cwd=repo))
ask_folder("git add", lambda repo: run("git", "-c", "core.symlinks=true", "add", "-A", cwd=repo))
ask_folder("cmd: dir", lambda repo: run("cmd", "/c", "dir", "/b", cwd=repo))
ask_folder("PowerShell: Get-ChildItem", lambda repo: run("powershell", "-NoProfile", "-Command", "Get-ChildItem", cwd=repo)[-60:])
ask_folder("Git Bash: ls -l", lambda repo: run(r"C:\Program Files\Git\bin\bash.exe", "-c", "ls -l", cwd=repo)[-60:])
ask_folder("Git Bash: ls -F", lambda repo: run(r"C:\Program Files\Git\bin\bash.exe", "-c", "ls -F", cwd=repo)[-60:])
ask_folder("node: fs.statSync of each name", lambda repo: run("node", "-e", "for (const f of require('fs').readdirSync('.')) try { require('fs').statSync(f) } catch {}", cwd=repo)[-60:])
ask_folder("DELIAS: a session in the repository", lambda repo: [run(exe, "hook", e, cwd=repo, stdin=json.dumps({"session_id": "s", "hook_event_name": e, "cwd": str(repo), "prompt": "When do the releases go out?", "source": "startup"}))[:30] for e in ("session-start", "prompt")])
ask_folder("DELIAS: a page or a tool names the link", lambda repo: get("/api/context", project=str(repo / "docs"), session="s", source="startup"))
ask_folder("DELIAS: a page or a tool names a folder behind it", lambda repo: get("/api/memories", project=str(repo / "docs" / "app")))
print("made, and asked by that alone:", connected() or "none")
said = {}
for name, n, question in asked:
    began = time.time()
    try:
        said[n] = question(n)
    except Exception as e:
        said[n] = f"{type(e).__name__}: {e}"
    print(f"{time.time() - began:5.1f} s  {name}")
run(exe, "daemon", "stop")
there = connected()
for name, n, _ in asked:
    print("ASKED " if n in there else "silent", name, "|", said[n])
