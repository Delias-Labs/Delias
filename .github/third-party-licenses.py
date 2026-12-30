"""Prints the license texts of the libraries inside the binary for one target:
every crate, the Rust standard library and, on Linux, the musl C library.

    python3 .github/third-party-licenses.py aarch64-apple-darwin > THIRD-PARTY-LICENSES.txt

The licenses of these libraries ask for their text to travel with the binary.
Run it from the repository after a build, which is when every crate is on disk.
It fails on a crate that has no license file and no entry in SAME_AS.
"""
import json, os, re, subprocess, sys

NAMES = re.compile(r"(un)?licen[sc]e|copying|copyright|notice", re.I)

# Published without the license file of the repository they come from: the text
# is in the sibling crate of the same repository.
SAME_AS = {"candle-nn": "candle-core", "candle-transformers": "candle-core", "pulp-wasm-simd-flag": "pulp"}

# Build dependencies whose C code is linked in, each with the license that must be found.
# A crate that moves it must not drop it unseen.
C_CODE = {"openssl-src": "openssl/LICENSE.txt", "sqlcipher-src": "sqlcipher/LICENSE-sqlcipher"}

# Windows would write other line ends, and stop at a letter it does not know.
sys.stdout.reconfigure(encoding="utf-8", newline="\n")

meta = json.loads(subprocess.run(
    ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", sys.argv[1]],
    stdout=subprocess.PIPE, check=True).stdout)
packages = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}

root = meta["resolve"]["root"]
seen, queue = set(), [root]
while queue:
    here = queue.pop()
    if here in seen:
        continue
    seen.add(here)
    for dep in nodes[here]["deps"]:
        if any(k["kind"] is None for k in dep["dep_kinds"]) or packages[dep["pkg"]]["name"] in C_CODE:
            queue.append(dep["pkg"])

def texts(crate):
    return sorted(os.path.join(d, f) for d, _, fs in os.walk(crate) for f in fs
                  if NAMES.match(f) and not f.endswith((".rs", ".pl", ".pm", ".h", ".c", ".py")))


def show(title, path):
    print(f"--- {title}\n")
    print(open(path, encoding="utf-8", errors="replace").read())


folders = {packages[i]["name"]: os.path.dirname(packages[i]["manifest_path"]) for i in seen}
printed, missing = set(), []
for p in sorted((packages[i] for i in seen - {root}), key=lambda p: (p["name"], p["version"])):
    print(f"\n{'=' * 78}\n{p['name']} {p['version']}  {p['license'] or ''}\n{p['repository'] or ''}\n")
    crate = os.path.dirname(p["manifest_path"])
    files = texts(crate)
    if not files and p["name"] in SAME_AS:
        crate = folders.get(SAME_AS[p["name"]], crate)
        files = texts(crate)
    if not files:
        missing.append(p["name"])
    for f in files:
        name = os.path.relpath(f, crate).replace(os.sep, "/")
        printed.add((p["name"], name))
        show(name, f)

sysroot = subprocess.run(["rustc", "--print", "sysroot"], stdout=subprocess.PIPE, text=True, check=True).stdout.strip()
print(f"\n{'=' * 78}\nThe Rust standard library\n")
show("COPYRIGHT-library.html", os.path.join(sysroot, "share/doc/rust/COPYRIGHT-library.html"))
if sys.argv[1].endswith("-musl"):
    print(f"\n{'=' * 78}\nmusl, the C library\n")
    show("COPYRIGHT", os.path.join(os.path.dirname(os.path.abspath(__file__)), "musl-COPYRIGHT.txt"))

missing += sorted(set(C_CODE.items()) - printed)
sys.exit(f"license texts not found: {missing}" if missing else 0)
