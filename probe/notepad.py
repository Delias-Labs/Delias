"""Does the Notepad of this Windows wait until its text is closed?"""
import os, subprocess, sys, tempfile, time

def start(name):
    path = os.path.join(tempfile.mkdtemp(), name)
    open(path, "w").write("text")
    begun = time.time()
    return subprocess.Popen(["notepad", path]), begun

def left(p, begun, within):
    try:
        p.wait(within)
        return f"left after {time.time() - begun:.2f} s with {p.returncode}"
    except subprocess.TimeoutExpired:
        return f"still there after {within} s"

print(sys.getwindowsversion())
subprocess.run(["where", "notepad"])
subprocess.run(["powershell", "-NoProfile", "-Command", "Get-AppxPackage *Notepad* | Select-Object Name, Version | Format-List"])
first = start("first.txt")
print("with no window open:", left(*first, 15))
second = start("second.txt")
print("with a window open: ", left(*second, 15))
subprocess.run(["powershell", "-NoProfile", "-Command", "Get-Process *notepad* | Select-Object Id, Path | Format-List"])
alias = os.path.expandvars(r"%LOCALAPPDATA%\Microsoft\WindowsApps\notepad.exe")
print("the Store's own command:", os.path.lexists(alias))
if os.path.lexists(alias):
    def start(name):
        path = os.path.join(tempfile.mkdtemp(), name)
        open(path, "w").write("text")
        return subprocess.Popen([alias, path]), time.time()
    third = start("third.txt")
    print("the Store's, none of its windows open:", left(*third, 15))
    fourth = start("fourth.txt")
    print("the Store's, one open:", left(*fourth, 15))
    subprocess.run(["powershell", "-NoProfile", "-Command", "Get-Process *notepad* | Select-Object Id, Path | Format-List"])
subprocess.run(["tasklist", "/v", "/fo", "csv", "/fi", "imagename eq notepad.exe"])
for p, _ in (first, second):
    if p.poll() is None:
        p.kill()
