"""How fast the port of a daemon that is frozen whole takes a connection.
python frozen.py <delias> <empty folder>"""
import os, pathlib, socket, subprocess, sys, time
import psutil
exe, home = os.path.abspath(sys.argv[1]), pathlib.Path(sys.argv[2]).resolve()
home.mkdir(parents=True, exist_ok=True)
port = 5894
env = {**os.environ, "HOME": str(home), "USERPROFILE": str(home), "DELIAS_HOME": str(home / "d"), "DELIAS_PORT": str(port),
       "DELIAS_KEY_FILE": str(home / "key"), "DELIAS_MODEL_URL": "", "DELIAS_UPDATE_URL": "", "DELIAS_LOCAL_URL": "", "DELIAS_CLAUDE": ""}
def tries(n):
    held, slow = [], 0
    for _ in range(n):
        t = time.perf_counter()
        try:
            held.append(socket.create_connection(("127.0.0.1", port), 0.3))
        except OSError as e:
            return f"{len(held)} taken, slowest {slow * 1000:.1f} ms, the next: {type(e).__name__}"
        slow = max(slow, time.perf_counter() - t)
    return f"{len(held)} taken, slowest {slow * 1000:.1f} ms"
daemon = subprocess.Popen([exe, "daemon", "run"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
try:
    until = time.time() + 30
    while True:
        try:
            socket.create_connection(("127.0.0.1", port), 1).close()
            break
        except OSError:
            assert time.time() < until, "it did not start"
            time.sleep(0.1)
    print("running:", tries(100), flush=True)
    psutil.Process(daemon.pid).suspend()
    print("frozen: ", tries(300), flush=True)
finally:
    daemon.kill()
