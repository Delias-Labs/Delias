"""What a search waits for when the user names their model server `localhost`, and it listens on 127.0.0.1 alone, as Ollama does.
python localhost.py <delias> <empty folder>"""
import http.server, json, os, pathlib, subprocess, sys, threading, time, urllib.request
exe, base = os.path.abspath(sys.argv[1]), pathlib.Path(sys.argv[2]).resolve()
class Server(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def answer(self, body):
        text = json.dumps(body).encode()
        self.send_response(200); self.send_header("Content-Type", "application/json"); self.send_header("Content-Length", str(len(text))); self.end_headers(); self.wfile.write(text)
    def do_GET(self):
        self.answer({"models": [{"name": "nomic-embed-text"}]} if "tags" in self.path else {"data": [{"id": "talker"}, {"id": "nomic-embed-text"}]})
    def do_POST(self):
        asked = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        given = asked.get("input", "")
        given = [given] if isinstance(given, str) else given
        if "embeddings" in self.path: self.server.asked += [time.time()]
        self.answer({"data": [{"index": i, "embedding": [1.0, 0.5, 0.25, 0.1]} for i, _ in enumerate(given)]} if "embeddings" in self.path else {"choices": [{"message": {"content": "[]"}}]})
    def log_message(self, *a): pass
def run(name, port):
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Server); server.asked = []
    threading.Thread(target=server.serve_forever, daemon=True).start()
    home = base / name.replace(".", "-"); home.mkdir(parents=True)
    env = {**os.environ, "HOME": str(home), "USERPROFILE": str(home), "DELIAS_HOME": str(home / "d"), "DELIAS_PORT": str(port), "DELIAS_KEY_FILE": str(home / "key"),
           "DELIAS_MODEL_URL": "", "DELIAS_UPDATE_URL": "", "DELIAS_LOCAL_URL": "", "DELIAS_CLAUDE": "", "DELIAS_EXTRACT_MODEL": "talker", "DELIAS_EXTRACT_BASE_URL": f"http://{name}:{server.server_port}/v1"}
    def ask(method, path, body=None):
        r = urllib.request.Request(f"http://127.0.0.1:{port}{path}", method=method, data=body and json.dumps(body).encode(), headers={"Content-Type": "application/json"})
        return json.load(urllib.request.urlopen(r, timeout=30))
    daemon = subprocess.Popen([exe, "daemon", "run"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        until = time.time() + 30
        while True:
            try: ask("GET", "/api/health"); break
            except OSError:
                assert time.time() < until; time.sleep(0.2)
        ask("POST", "/api/memories", {"content": "deploys go out on Fridays", "project": ""})
        until = time.time() + 40
        while ask("GET", "/api/status")["memories"]["embedded"] < 1 and time.time() < until: time.sleep(0.5)
        said = [f"embedded {ask('GET', '/api/status')['memories']['embedded']}"]
        for _ in range(3):
            time.sleep(17)  # an idle connection is let go after 15 s
            t, before = time.time(), len(server.asked)
            ask("GET", "/api/search?q=when+do+deploys+go+out")
            took = time.time() - t
            time.sleep(1.5)
            said += [f"search {took * 1000:.0f} ms, server asked {'after %.0f ms' % ((server.asked[before] - t) * 1000) if len(server.asked) > before else 'never'}"]
        log = (home / "d" / "deliasd.log").read_text(encoding="utf-8", errors="replace") if (home / "d" / "deliasd.log").exists() else ""
        print(name, *said, f"fell back to keywords: {log.count('no query vector within')}", sep="\n    ", flush=True)
    finally:
        daemon.kill()
threads = [threading.Thread(target=run, args=a) for a in (("localhost", 5871), ("127.0.0.1", 5872))]
[t.start() for t in threads]; [t.join() for t in threads]
