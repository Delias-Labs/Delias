"""Run a command inside a job that lets nobody leave, as strict as Windows makes them.
python job.py <command> [arguments]"""
import ctypes, subprocess, sys
from ctypes import wintypes as w
import psutil
k = ctypes.WinDLL("kernel32", use_last_error=True)
k.CreateJobObjectW.restype = w.HANDLE
k.CreateJobObjectW.argtypes = [w.LPVOID, w.LPCWSTR]
k.SetInformationJobObject.argtypes = [w.HANDLE, ctypes.c_int, w.LPVOID, w.DWORD]
k.AssignProcessToJobObject.argtypes = [w.HANDLE, w.HANDLE]
class Basic(ctypes.Structure):
    _fields_ = [("a", w.LARGE_INTEGER), ("b", w.LARGE_INTEGER), ("flags", w.DWORD), ("c", ctypes.c_size_t), ("d", ctypes.c_size_t),
                ("active", w.DWORD), ("e", ctypes.c_size_t), ("f", w.DWORD), ("g", w.DWORD)]
class Limits(ctypes.Structure):
    _fields_ = [("basic", Basic), ("io", ctypes.c_ulonglong * 6), ("memory", ctypes.c_size_t * 4)]
KILL_ON_CLOSE, ACTIVE, DIE = 0x2000, 0x8, 0x400
wrong = 0
for name, flags, ui in [("ends its children", KILL_ON_CLOSE, 0), ("and rules their windows", KILL_ON_CLOSE, 0xFF), ("and counts them", KILL_ON_CLOSE | ACTIVE | DIE, 0xFF)]:
    job = k.CreateJobObjectW(None, None)
    limits = Limits(basic=Basic(flags=flags, active=100))
    assert k.SetInformationJobObject(job, 9, ctypes.byref(limits), ctypes.sizeof(limits)), ctypes.get_last_error()
    assert k.SetInformationJobObject(job, 4, ctypes.byref(w.DWORD(ui)), 4), ctypes.get_last_error()
    p = subprocess.Popen(sys.argv[1:], creationflags=0x4, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    assert k.AssignProcessToJobObject(job, int(p._handle)), ctypes.get_last_error()
    psutil.Process(p.pid).resume()
    said = p.communicate(timeout=120)[0].decode("utf-8", "replace")
    wrong += p.returncode != 0
    print(f"in a job that {name}: exit {p.returncode}", *[l for l in said.splitlines() if "test " in l], sep="\n    ", flush=True)
sys.exit(wrong)
