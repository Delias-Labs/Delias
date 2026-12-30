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
for what, command in [("the program", [at + r"\Notepad\Notepad.exe"]), ("its command", [alias]), ("plain notepad", ["notepad"])]:
    for n in "one", "two":
        print(f"RESULT {what}, {n}:", left(command, f"{what.split()[-1]}-{n}.txt"))
print("RESULT running:", ps("Get-Process *notepad* | ForEach-Object { \"$($_.Id) $($_.Path) [$($_.MainWindowTitle)]\" }"))
