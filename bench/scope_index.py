"""What the scope and shadowing indexes are worth, timed on a copy of the store
`bench/budgets.py --scopes --home DIR` leaves in DIR/.delias/delias.db.

    python3 -I bench/scope_index.py DIR/.delias/delias.db

Times the rows half a recall may answer from (one project and the global
shelf), asked the way `View::select` asks for them, less its branch for what
was shared with a scope, with and without each index. Python's own SQLite, not the one built into the binary. Costs no tokens.

Known limit: Python's SQLite cannot read an encrypted store, which every store
is since the store was encrypted at rest; this reads only a plaintext one.
"""
import os, shutil, sqlite3, statistics, sys, tempfile, time

work = os.path.join(tempfile.mkdtemp(prefix="delias-scope-index-"), "delias.db")
shutil.copy(sys.argv[1], work)
db = sqlite3.connect(work)
links = "shadows" in [r[1] for r in db.execute("PRAGMA table_info(memories)")]
P = "/work/project-03"
HELD = "'subagent','unvouched','transient','retold-candidate'"
SHADOW = (" AND rowid NOT IN (SELECT g.rowid FROM memories p JOIN memories g ON g.id = p.shadows "
          "AND g.scope IS p.scope WHERE p.project = ? AND p.status = 'active' "
          f"AND p.shadows IS NOT NULL AND p.agent NOT IN ({HELD}))")
THREE = ["team:t0", "team:t1", "team:t2"]


def query(scopes, shadowing):
    cond = f" AND scope IN ({','.join('?' * len(scopes))})" if scopes else ""
    own = "SELECT rowid FROM memories WHERE (status = 'active') AND project = ?" + cond
    glob = "SELECT rowid FROM memories WHERE (status = 'active') AND project IS NULL" + cond
    glob += SHADOW if shadowing else ""
    return own + " UNION ALL " + glob, [P, *scopes, *scopes] + ([P] if shadowing else [])


def timed(name, scopes, shadowing, n=200):
    if shadowing and not links:
        return
    sql, args = query(scopes, shadowing)
    for _ in range(20):
        db.execute(sql, args).fetchall()
    xs = []
    for _ in range(n):
        t = time.perf_counter()
        db.execute(sql, args).fetchall()
        xs.append((time.perf_counter() - t) * 1000)
    xs.sort()
    print(f"{name:40} median {statistics.median(xs):5.2f} ms  p95 {xs[int(n * .95)]:5.2f} ms")


print("sqlite", sqlite3.sqlite_version, "rows", db.execute("SELECT count(*) FROM memories").fetchone()[0],
      "links", db.execute("SELECT count(*) FROM memories WHERE shadows IS NOT NULL").fetchone()[0] if links else 0)
timed("no view", [], False)
timed("no view, shadowing", [], True)
timed("three scopes", THREE, False)
timed("three scopes, shadowing", THREE, True)
db.execute("DROP INDEX idx_mem_scope")
timed("three scopes, without idx_mem_scope", THREE, False)
if links:
    db.execute("DROP INDEX idx_mem_shadows")
    timed("no view, shadowing, without idx_mem_shadows", [], True)
shutil.rmtree(os.path.dirname(work))
