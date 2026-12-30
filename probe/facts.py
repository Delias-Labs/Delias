"""What Windows really does in the cases the sweep found by reading. Nothing of Delias runs."""
import ctypes, json, os, subprocess, sys, time
from ctypes import wintypes
from pathlib import Path

work = Path(sys.argv[1]); work.mkdir(parents=True, exist_ok=True)
def run(*a, cwd=None, inp=None, env=None):
    r = subprocess.run([str(x) for x in a], cwd=cwd, input=inp, capture_output=True, env={**os.environ, **(env or {})}, timeout=120)
    return r.returncode, (r.stdout + r.stderr).decode("utf-8", "replace").strip()[:600]
def say(name, *what): print(f"## {name}:", *what, flush=True)
shells = ("powershell", "pwsh")
show = work / "argv.py"; show.write_text("import sys; print(sys.argv[1:])")

# 14: a folder some process works in
d = work / "project"; d.mkdir()
p = subprocess.Popen(["ping", "-n", "60", "127.0.0.1"], cwd=d, stdout=subprocess.DEVNULL)
time.sleep(1)
for what, do in (("rename", lambda: d.rename(work / "renamed")), ("rename its parent", lambda: None), ("delete", lambda: d.rmdir())):
    try: do(); say(f"14 {what} the folder a process works in", "works", d.exists())
    except OSError as e: say(f"14 {what} the folder a process works in", e)
p.kill()

# 21: npx under the policy of a client
for s in shells:
    for c in ("npx --version", "npx.cmd --version"):
        say(f"21 {s} Restricted: {c}", run(s, "-NoProfile", "-ExecutionPolicy", "Restricted", "-Command", c))
say("21 where", run("where", "npx"))

# 32: tar and letters outside the code page
odd = work / "Łж名 [t]"; odd.mkdir()
(odd / "x.txt").write_text("x")
say("32 pack", run("python", "-c", "import tarfile; t=tarfile.open('x.tar.gz','w:gz'); t.add('x.txt'); t.close()", cwd=odd))
for s in shells:
    whole = f"& \"$env:SystemRoot\\System32\\tar.exe\" -xzf '{odd}\\x.tar.gz' -C '{odd}'; $LASTEXITCODE"
    inside = f"Push-Location -LiteralPath '{odd}'; & \"$env:SystemRoot\\System32\\tar.exe\" -xzf x.tar.gz; $LASTEXITCODE; (Get-Location).Path"
    say(f"32 {s} by full path", run(s, "-NoProfile", "-Command", whole))
    say(f"32 {s} from inside", run(s, "-NoProfile", "-Command", inside))
    say(f"34 {s} Test-Path", run(s, "-NoProfile", "-Command", f"Test-Path '{odd}\\x.txt'; Test-Path -LiteralPath '{odd}\\x.txt'"))
    out = f"Push-Location -LiteralPath '{odd}'; Invoke-WebRequest -UseBasicParsing https://raw.githubusercontent.com/Delias-Labs/Delias/main/LICENSE -OutFile got-{s}; Test-Path -LiteralPath got-{s}"
    say(f"34 {s} download into such a folder", run(s, "-NoProfile", "-Command", out))

# 6: one spelling of a folder someone names
for s in shells:
    f = "$ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath"
    for given in ("C:/Users/me/.local/bin", "C:\\a\\..\\b\\", "rel/ative", "~/x", "C:\\[t]\\no", "c:/x"):
        say(f"6 {s} {given}", run(s, "-NoProfile", "-Command", f"{f}('{given}')", cwd=work))

# 3: the other apostrophes
q = work / "Jane O’Neil"; q.mkdir()
(q / "say.cmd").write_text("@echo ran %*")
for s in shells:
    say(f"3 {s} as it is", run(s, "-NoProfile", "-Command", f"& '{q}\\say.cmd' hook stop"))
    doubled = f"{q}\\say.cmd".replace("’", "’’")
    say(f"3 {s} doubled", run(s, "-NoProfile", "-Command", f"& '{doubled}' hook stop"))

# 25: an empty argument
for s in shells:
    for a in ('--steering-key ""', "--steering-key=", '--steering-key=""'):
        say(f"25 {s} {a}", run(s, "-NoProfile", "-Command", f"& '{sys.executable}' '{show}' {a}"))
    say(f"27 {s} single quotes", run(s, "-NoProfile", "-Command", f"& '{sys.executable}' '{show}' 'budget is $70K, May'"))

# 49: the write time of a file held open, as Rust's metadata asks
k = ctypes.WinDLL("kernel32", use_last_error=True)
class Info(ctypes.Structure):
    _fields_ = [("attr", wintypes.DWORD), ("born", wintypes.FILETIME), ("read", wintypes.FILETIME), ("wrote", wintypes.FILETIME), ("rest", wintypes.DWORD * 6)]
k.CreateFileW.restype = wintypes.HANDLE
def wrote(path):
    h = k.CreateFileW(str(path), 0, 7, None, 3, 0x02000000, None)
    i = Info(); k.GetFileInformationByHandle(wintypes.HANDLE(h), ctypes.byref(i)); k.CloseHandle(wintypes.HANDLE(h))
    return ((i.wrote.dwHighDateTime << 32) + i.wrote.dwLowDateTime) / 1e7 - 11644473600
f = open(work / "rollout.jsonl", "ab", buffering=0); start = time.time(); f.write(b"a\n")
time.sleep(3); f.write(b"b\n"); second = time.time(); time.sleep(2)
say("49 seconds after opening: written", round(second - start, 1), "| by handle", round(wrote(work / "rollout.jsonl") - start, 1), "| by listing", round(next(e for e in os.scandir(work) if e.name == "rollout.jsonl").stat().st_mtime - start, 1))
f.close(); say("49 after closing by handle", round(wrote(work / "rollout.jsonl") - start, 1))

# 5: who starts what under npm exec and npx
pkg = work / "pkg"; pkg.mkdir()
(pkg / "package.json").write_text(json.dumps({"name": "tree-probe", "version": "1.0.0", "bin": {"tree-probe": "t.js"}}))
(pkg / "t.js").write_text("""#!/usr/bin/env node
const {execFileSync}=require('child_process');
console.log(execFileSync('powershell',['-NoProfile','-Command',`$p=${process.pid}; while($p){$x=Get-CimInstance Win32_Process -Filter "ProcessId=$p"; if(-not $x){break}; "$($x.Name) | $($x.CommandLine)"; $p=$x.ParentProcessId}`]).toString())
""")
for c in (["npm.cmd", "exec", "--yes", "--package", pkg, "--", "tree-probe"], ["npx.cmd", "--yes", "--package", pkg, "tree-probe"]):
    r = subprocess.run([str(x) for x in c], cwd=work, capture_output=True, timeout=120)
    say(f"5 {c[0]}", (r.stdout + r.stderr).decode("utf-8", "replace").strip()[:1800])

# 41: a mapped drive
(Path("C:/t-probe/app")).mkdir(parents=True, exist_ok=True)
say("41 map", run("net", "use", "Z:", "\\\\localhost\\C$\\t-probe"))
say("41 node's folder", run("node", "-e", "console.log(process.cwd())", cwd="Z:\\app"))
say("41 real", os.path.realpath("Z:\\app"))

# 2: who may read a file outside the profile, and rights on a disk that keeps none
g = Path("C:/t-probe/export.json"); g.write_text("x"); say("2 C:\\t-probe", run("icacls", g))
script = work / "disk.txt"
script.write_text(f"create vdisk file={work}\\f.vhd maximum=64\nattach vdisk\ncreate partition primary\nformat fs=fat32 quick\nassign letter=Y\n")
say("2 fat disk", run("diskpart", "/s", script)[0])
fat = Path("Y:/export.json")
try:
    fat.write_text("x"); say("2 fat", run("icacls", fat, "/inheritance:r", "/grant:r", f"{os.environ['USERNAME']}:F"))
    a = ctypes.WinDLL("advapi32"); sd = ctypes.c_void_p()
    a.ConvertStringSecurityDescriptorToSecurityDescriptorW("D:P(A;;FA;;;OW)(A;;FA;;;SY)(A;;FA;;;BA)", 1, ctypes.byref(sd), None)
    say("2 SetFileSecurityW on fat", a.SetFileSecurityW(str(fat), 4, sd), ctypes.get_last_error())
    say("2 SetFileSecurityW on ntfs", a.SetFileSecurityW(str(g), 4, sd), run("icacls", g))
    say("2 still written by its owner", g.write_text("y"))
except OSError as e: say("2 fat", e)

# 31: scripts forbidden by the company
say("31 set", run("reg", "add", r"HKLM\Software\Policies\Microsoft\Windows\PowerShell", "/v", "EnableScripts", "/t", "REG_DWORD", "/d", "0", "/f"))
(work / "s.ps1").write_text("Write-Output ran-from-a-file")
say("31 -File with Bypass", run("powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", work / "s.ps1"))
say("31 from its input", run("powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", "iex ([Console]::In.ReadToEnd())", inp=b"Write-Output ran-from-input"))
run("reg", "delete", r"HKLM\Software\Policies\Microsoft\Windows\PowerShell", "/f")
say("15 wsl", run("wsl", "--status"))
