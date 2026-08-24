#!/usr/bin/env python3
"""Token-level F1 with Porter stemming — LoCoMo's official metric.

The LLM judge that the memory products quote is layered on top of this, and it
is not deterministic: the same answer, byte for byte, has been graded both ways
in two runs here. F1 is arithmetic, so a change of one point is a change rather
than a mood, which is what makes it usable during development.

Both are reported. F1 compares against the benchmark's own baselines; the judge
compares against what competitors publish.

    python3 bench/score.py results.json [results2.json ...]
"""
import json, re, sys

# Porter, as in the SQuAD/LoCoMo evaluation scripts. Written out rather than
# imported so the benchmark has no dependency to install and no version of
# nltk to disagree about.
_STEP2 = {"ational": "ate", "tional": "tion", "enci": "ence", "anci": "ance",
          "izer": "ize", "abli": "able", "alli": "al", "entli": "ent",
          "eli": "e", "ousli": "ous", "ization": "ize", "ation": "ate",
          "ator": "ate", "alism": "al", "iveness": "ive", "fulness": "ful",
          "ousness": "ous", "aliti": "al", "iviti": "ive", "biliti": "ble"}
_STEP3 = {"icate": "ic", "ative": "", "alize": "al", "iciti": "ic",
          "ical": "ic", "ful": "", "ness": ""}
_STEP4 = ("al", "ance", "ence", "er", "ic", "able", "ible", "ant", "ement",
          "ment", "ent", "ou", "ism", "ate", "iti", "ous", "ive", "ize")


def _measure(word):
    """Porter's m: the count of vowel-consonant sequences."""
    forms = "".join("V" if c in "aeiou" else "C" for c in word)
    return len(re.findall(r"VC", forms))


def stem(w):
    if len(w) <= 2:
        return w
    # step 1a
    for suf, rep in (("sses", "ss"), ("ies", "i"), ("ss", "ss"), ("s", "")):
        if w.endswith(suf):
            w = w[: len(w) - len(suf)] + rep
            break
    # step 1b, the common cases only
    if w.endswith("eed"):
        if _measure(w[:-3]) > 0:
            w = w[:-1]
    else:
        for suf in ("ed", "ing"):
            if w.endswith(suf) and re.search(r"[aeiou]", w[: -len(suf)]):
                w = w[: -len(suf)]
                if w.endswith(("at", "bl", "iz")):
                    w += "e"
                break
    if w.endswith("y") and re.search(r"[aeiou]", w[:-1]):
        w = w[:-1] + "i"
    for table in (_STEP2, _STEP3):
        for suf, rep in table.items():
            if w.endswith(suf) and _measure(w[: -len(suf)]) > 0:
                w = w[: -len(suf)] + rep
                break
    for suf in _STEP4:
        if w.endswith(suf) and _measure(w[: -len(suf)]) > 1:
            w = w[: -len(suf)]
            break
    if w.endswith("e") and _measure(w[:-1]) > 1:
        w = w[:-1]
    return w


ARTICLES = re.compile(r"\b(a|an|the)\b")


def normalise(text):
    text = str(text or "").lower()
    text = re.sub(r"[^\w\s]", " ", text)
    text = ARTICLES.sub(" ", text)
    return [stem(t) for t in text.split()]


def f1(prediction, reference):
    pred, ref = normalise(prediction), normalise(reference)
    if not pred or not ref:
        return float(pred == ref)
    common = 0
    pool = list(ref)
    for t in pred:
        if t in pool:
            pool.remove(t)
            common += 1
    if common == 0:
        return 0.0
    precision, recall = common / len(pred), common / len(ref)
    return 2 * precision * recall / (precision + recall)


NAMES = {1: "multi-hop", 2: "temporal", 3: "open-domain", 4: "single-hop", 5: "adversarial"}


def report(path):
    rows = json.load(open(path))
    # Adversarial has no reference answer to overlap with — the reference is
    # the plausible wrong one — so F1 there would reward saying it.
    scored = [r for r in rows if r["category"] != 5]
    overall = sum(f1(r["given"], r["reference"]) for r in scored) / len(scored)
    adv = [r for r in rows if r["category"] == 5]

    # A missing verdict is missing, not wrong. And a partly graded run is
    # worse than an ungraded one: what survives is the verdicts settled
    # without a judge — refusals, all of them wrong — so the average of what
    # is left reads as catastrophe. Either the judge finished or the column
    # says nothing.
    ungraded = sum(1 for r in rows if r["correct"] is None)

    def pct(subset):
        if ungraded:
            return "—"
        return f"{sum(bool(r['correct']) for r in subset) / len(subset):.1%}"

    print(f"\n{path}   ({len(rows)} questions)")
    print(f"  {'':14} {'F1':>7} {'judge':>7}")
    for cat in sorted({r["category"] for r in scored}):
        sub = [r for r in scored if r["category"] == cat]
        print(f"  {NAMES.get(cat, cat):14} "
              f"{sum(f1(r['given'], r['reference']) for r in sub) / len(sub):7.1%} {pct(sub):>7}")
    if adv:
        print(f"  {'adversarial':14} {'—':>7} {pct(adv):>7}")
    print(f"  {'OVERALL':14} {overall:7.1%} {pct(scored):>7}")
    if ungraded:
        print(f"  (judge incomplete: {ungraded} of {len(rows)} ungraded, so that column is withheld)")


if __name__ == "__main__":
    for p in sys.argv[1:]:
        report(p)
