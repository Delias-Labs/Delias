"""Would a different embedder move the right note into the top 30?

Simulates the daemon's hybrid search with another model's vectors in place of
the store's: same bm25 lists from the same store, same reciprocal-rank fusion,
same K. No Rust changed, nothing called over the network. This is how a
candidate embedder is judged before anyone writes a line to support it.

  python3 -m venv /tmp/e5 && /tmp/e5/bin/pip install onnxruntime tokenizers numpy
  # drop onnx/model_qint8_avx512_vnni.onnx + tokenizer.json from the HF repo into MODEL_DIR
  /tmp/e5/bin/python bench/embedder_sim.py MODEL_DIR /path/to/delias.db

Measured 3 Sep 2026 with intfloat/multilingual-e5-small (int8) against the
shipped model2vec table: right note in top 30 83% -> 90% (conv-26), 72% -> 79%
(conv-30); answer words in the 30 recalled notes 64% -> 72% on both.

Known limit: Python's SQLite cannot read an encrypted store, which every store
is since the store was encrypted at rest; this reads only a plaintext one.
"""
import json, re, sqlite3, sys, time
import numpy as np, onnxruntime as ort
from tokenizers import Tokenizer

D = sys.argv[1]
tok = Tokenizer.from_file(f"{D}/tokenizer.json"); tok.enable_truncation(512); tok.enable_padding()
sess = ort.InferenceSession(f"{D}/model_qint8_avx512_vnni.onnx", providers=["CPUExecutionProvider"])

def embed(texts, batch=32):
    out = []
    for i in range(0, len(texts), batch):
        enc = tok.encode_batch(texts[i:i + batch])
        ids = np.array([e.ids for e in enc], dtype=np.int64)
        mask = np.array([e.attention_mask for e in enc], dtype=np.int64)
        h = sess.run(None, {"input_ids": ids, "attention_mask": mask, "token_type_ids": np.zeros_like(ids)})[0]
        m = mask[..., None].astype(np.float32)
        v = (h * m).sum(1) / m.sum(1)                       # mean pooling, as e5 specifies
        out.append(v / np.linalg.norm(v, axis=1, keepdims=True))
    return np.vstack(out)

db = sqlite3.connect(sys.argv[2])
STOP = set("a about all am an and any are as at be been but by can did do does for from get had has have how i if in is it its me my no not of on or our out so some than that the their them then there these they this to up us was we were what when where which who why will with would you your".split())
NAMES = {"caroline", "melanie", "mel"}
def words(s): return [w for w in re.findall(r"[a-z0-9']+", str(s).lower()) if len(w) > 2]
def terms(q): return [t for t in re.findall(r"[a-z0-9']+", q.lower()) if t not in STOP]
K = 60.0

for conv, project in (("conv-26", "/bench/-bench-conv-26"), ("conv-30", "/bench/-bench-conv-30")):
    sample = next(s for s in json.load(open(__import__("os").path.join(__import__("os").path.dirname(__file__), "locomo.json"))) if s["sample_id"] == conv)
    qa = [q for q in sample["qa"] if q.get("category") != 5 and q.get("answer")]
    notes = db.execute("select rowid, content from memories where project=? and status='active'", (project,)).fetchall()
    rowids = [r[0] for r in notes]; texts = [r[1] for r in notes]
    t0 = time.time(); N = embed([f"passage: {t}" for t in texts]); Q = embed([f"query: {q['question']}" for q in qa])
    print(f"{conv}: embedded {len(texts)} notes + {len(qa)} questions in {time.time() - t0:.1f}s")

    def right(q):
        rw = words(q["answer"]); qw = [w for w in words(q["question"]) if w not in NAMES | {"what", "when", "where", "which", "does", "did", "how", "who"}]
        def sc(t): t = t.lower(); r = sum(w in t for w in rw) / len(rw) if rw else 0; k = sum(w in t for w in qw); return (r >= 0.6 and k >= 1, r + 0.1 * k)
        b = max(notes, key=lambda n: sc(n[1])); return b[0] if sc(b[1])[0] else None
    def loose(q, top): return sum(w in "\n".join(texts[rowids.index(r)] for r in top).lower() for w in words(q["answer"])) / max(len(words(q["answer"])), 1) >= 0.6

    res = {}
    for mode in ("bm25 only", "bm25 + e5 (RRF)", "e5 only"):
        strict = have = loose_hit = 0
        for qi, q in enumerate(qa):
            t = terms(q["question"]); kw = []
            if t:
                kw = [r[0] for r in db.execute("select m.rowid from memories_fts f join memories m on m.rowid=f.rowid where memories_fts match ? and m.status='active' and (m.project=? or m.project is null) order by bm25(memories_fts) limit 90", (" OR ".join(f'"{x}"' for x in t), project))]
            sims = N @ Q[qi]; order = np.argsort(-sims)
            vec = [rowids[i] for i in order[:90] if sims[i] >= 0.0]
            fused = {}
            if mode != "e5 only":
                for r, rid in enumerate(kw): fused[rid] = fused.get(rid, 0) + 1 / (K + r + 1)
            if mode != "bm25 only":
                for r, rid in enumerate(vec): fused[rid] = fused.get(rid, 0) + 1 / (K + r + 1)
            top = [rid for rid, _ in sorted(fused.items(), key=lambda kv: -kv[1])[:30]]
            rid = right(q)
            if rid is not None: have += 1; strict += rid in top
            loose_hit += loose(q, top)
        print(f"  {mode:18} right note in top-30 {strict:3}/{have} = {strict / have:4.0%}   answer words in top-30 {loose_hit:3}/{len(qa)} = {loose_hit / len(qa):4.0%}")
