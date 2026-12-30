"""Does the Notepad with tabs of this Windows wait until its text is closed?"""
import os, subprocess, tempfile, time

def ps(line):
    return subprocess.run(["powershell", "-NoProfile", "-Command", line], capture_output=True, text=True).stdout.strip()

def left(command, name, within=12):
    path = os.path.join(tempfile.mkdtemp(), name)
    open(path, "w").write("text")
    begun = time.time()
    try:
        p = subprocess.Popen([*command, path])
    except OSError as e:
        return f"does not start: {e}"
    try:
        p.wait(within)
        return f"left after {time.time() - begun:.2f} s with {p.returncode}"
    except subprocess.TimeoutExpired:
        return f"still there after {within} s"

at = ps("(Get-AppxPackage Microsoft.WindowsNotepad).InstallLocation")
print("RESULT installed at:", at)
print("RESULT manifest:", ps(f"(Select-String -Path '{at}\\AppxManifest.xml' -Pattern 'Executable=|ExecutionAlias|Alias=').Line"))
ps(f"Add-AppxPackage -Register -DisableDevelopmentMode -ForceApplicationShutdown '{at}\\AppxManifest.xml'")
alias = os.path.expandvars(r"%LOCALAPPDATA%\Microsoft\WindowsApps\notepad.exe")
print("RESULT its command is there:", os.path.lexists(alias))
begun, runs = time.time(), []
for n in range(3):
    path = os.path.join(tempfile.mkdtemp(), f"text-{n}.txt")
    open(path, "w").write("text")
    runs.append([n, time.time(), subprocess.Popen([alias, path]), None])
    until = time.time() + 40
    while time.time() < until:
        for r in runs:
            if r[3] is None and r[2].poll() is not None:
                r[3] = time.time() - r[1]
                print(f"RESULT text {r[0]} (pid {r[2].pid}) left {r[3]:.1f} s after its start with {r[2].returncode}", flush=True)
        time.sleep(0.1)
    print(f"RESULT after start {n}:", ps("Get-Process *notepad* | ForEach-Object { \"$($_.Id) [$($_.MainWindowTitle)] $($_.StartTime.ToString('HH:mm:ss'))\" }"), "| started pid", runs[-1][2].pid, flush=True)
