#!/usr/bin/env bash
# The v14 golden: a store filled over HTTP by the binary of the last commit
# before memory scopes, and what that binary answered on it.
#
#   tests/fixtures/v14/make.sh /path/to/noesis-built-at-d75ce98
#
# Writes noesis.db and golden.json next to itself. Run it only with a binary
# built from the commit the golden pins (d75ce98): rerun with a newer one and
# the test that reads these files compares that binary with itself.
#
# Synthetic data only. No embedder and no model, so search is by keyword and
# every answer is a function of the file. Timestamps are rewritten to one a
# minute in insertion order, so nothing is ordered by a tie within a second.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
BIN=${1:?usage: make.sh /path/to/noesis}
WORK=$(mktemp -d "${TMPDIR:-/tmp}/noesis-v14.XXXXXX")
PORT=$(python3 -I -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])')
URL=http://127.0.0.1:$PORT
PID=

start() {
  env -i PATH="$PATH" HOME="$WORK" NOESIS_HOME="$WORK/.noesis" NOESIS_PORT="$PORT" \
    NOESIS_MODEL_URL="" NOESIS_LOCAL_URL="" NOESIS_UPDATE_URL="" \
    "$BIN" daemon run > "$WORK/daemon.log" 2>&1 &
  PID=$!
  for _ in $(seq 100); do curl -fsS "$URL/api/health" > /dev/null 2>&1 && return; sleep 0.1; done
  cat "$WORK/daemon.log" >&2; exit 1
}
stop() { kill "$PID"; wait "$PID" 2>/dev/null || true; }
trap 'kill $PID 2>/dev/null || true; rm -rf "$WORK"' EXIT

# POST a memory; prints its id.
CONF=70
add() { # content type subject project [agent] [session]
  CONF=$((CONF + 1))
  python3 -I -c 'import json,sys
c,t,s,p,a,sess,conf=sys.argv[1:]
b={"content":c,"type":t,"confidence":int(conf)/100}
if s: b["subject"]=s
if p: b["project"]=p
if a: b["agent"]=a
if sess: b["session_id"]=sess
print(json.dumps(b))' "$1" "$2" "$3" "$4" "${5:-}" "${6:-}" "$CONF" |
  curl -fsS -H 'content-type: application/json' -d @- "$URL/api/memories" |
  python3 -I -c 'import json,sys;print(json.load(sys.stdin)["id"])'
}
supersede() { # old-id content type subject project [session]
  CONF=$((CONF + 1))
  python3 -I -c 'import json,sys
c,t,s,p,sess,conf=sys.argv[1:]
b={"content":c,"type":t,"subject":s,"project":p,"confidence":int(conf)/100}
if sess: b["session_id"]=sess
print(json.dumps(b))' "$2" "$3" "$4" "$5" "${6:-}" "$CONF" |
  curl -fsS -H 'content-type: application/json' -d @- "$URL/api/memories/$1/supersede" |
  python3 -I -c 'import json,sys;print(json.load(sys.stdin)["id"])'
}

start
A=/work/alpha B=/work/beta
# Said before the global one on its subject: never hides it, in beta or anywhere.
add "Beta deploys every day at noon." semantic "deploy day" $B > /dev/null
# The global shelf.
add "Deploys happen on Tuesdays." semantic "deploy day" "" > /dev/null
add "Every patch needs one reviewer before it is merged." procedural "review rule" "" > /dev/null
add "The user prefers a terminal editor." semantic "editor" "" > /dev/null
add "The user prefers answers in Russian." semantic "" "" > /dev/null
add "Last week the user moved to a new laptop." episodic "laptop" "" > /dev/null
# Alpha. The one pair that differs once scopes shadow: newer, same subject and
# type as a global memory, active and pushed.
add "Alpha deploys on Thursdays." semantic "deploy day" $A > /dev/null
# Three that must not shadow: an episode, one held back, one of another type.
add "On Monday the alpha deploy pipeline failed on a flaky cache test." episodic "deploy day" $A > /dev/null
add "Alpha patches are self-approved." procedural "review rule" $A unvouched > /dev/null
add "Alpha's generated files skip the formatter." procedural "editor" $A > /dev/null
add "Run the formatter before every commit in alpha." procedural "formatting" $A > /dev/null
# A chain of versions.
old=$(add "The alpha database is Postgres 15." semantic "database" $A)
supersede "$old" "The alpha database is Postgres 16." semantic "database" $A > /dev/null
# A session that replaced a fact and was then discarded: the fact comes back.
cache=$(add "The alpha cache is Memcached." semantic "cache" $A)
supersede "$cache" "The alpha cache is Redis." semantic "cache" $A sess-discard-1 > /dev/null
add "Alpha tried a session store in the cache." semantic "sessions" $A "" sess-discard-1 > /dev/null
curl -fsS -X DELETE "$URL/api/sessions/sess-discard-1" > /dev/null
# Beta: on a global subject, but of another type.
add "Beta reviews need two approvals." semantic "review rule" $B > /dev/null
# Rules: a pin and a candidate.
add "Answer in English in alpha." procedural "" $A retold > /dev/null
add "Keep beta's changelog in the repository root." procedural "" $B retold-candidate > /dev/null
stop

python3 -I - "$WORK/.noesis/noesis.db" <<'PY'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
T0 = 1767225600  # 2026-01-01
db.execute("UPDATE memories SET created_at = ?1 + rowid * 60, updated_at = ?1 + rowid * 60, "
           "said_at = ?1 + rowid * 60", (T0,))
db.commit()
db.execute("PRAGMA wal_checkpoint(TRUNCATE)")
db.close()
PY
cp "$WORK/.noesis/noesis.db" "$WORK/pristine.db"

start
chain=$(curl -fsS "$URL/api/memories?project=%2Fwork%2Falpha" |
  python3 -I -c 'import json,sys;print([m["id"] for m in json.load(sys.stdin) if "Postgres" in m["content"]][0])')
python3 -I - "$URL" "$HERE/golden.json" "$chain" <<'PY'
import json, sys, urllib.request
url, out, chain = sys.argv[1:]
A, B = "%2Fwork%2Falpha", "%2Fwork%2Fbeta"
paths = [
    f"/api/context?project={A}",
    f"/api/context?project={B}",
    f"/api/search?q=deploy&project={A}",
    f"/api/search?q=deploy&project={B}",
    "/api/search?q=deploy",
    f"/api/search?q=review+editor&project={A}",
    f"/api/search?q=deploy&project={A}&scope=only",
    "/api/search?q=deploy&scope=global",
    "/api/memories",
    f"/api/memories?project={A}",
    f"/api/memories?project={A}&scope=with_global",
    f"/api/memories?project={B}&scope=with_global",
    "/api/memories?scope=global",
    "/api/memories?status=all&limit=100",
    "/api/rules",
    f"/api/rules?project={A}",
    f"/api/memories/{chain}",
]
golden = []
for p in paths:
    with urllib.request.urlopen(url + p) as r:
        golden.append({"path": p, "response": json.load(r)})
json.dump(golden, open(out, "w"), indent=1, ensure_ascii=False, sort_keys=True)
open(out, "a").write("\n")
PY
stop
cp "$WORK/pristine.db" "$HERE/noesis.db"
echo "wrote $HERE/noesis.db and $HERE/golden.json"
