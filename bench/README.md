# Benchmarks

## LoCoMo — 58.8%

First measured 20 August 2026, on `gemini-3.5-flash-lite` for extraction,
answering and judging. One conversation (`conv-26`), 19 sessions, 419 turns,
199 questions. Raw results in `results-locomo-conv26.json`.

| | | |
|---|---|---|
| adversarial | **93.6%** | 44/47 — refuses questions whose premise was never said |
| temporal | 70.3% | 26/37 |
| single-hop | 45.7% | 32/70 |
| multi-hop | 40.6% | 13/32 |
| open-domain | 15.4% | 2/13 |
| **overall** | **58.8%** | 117/199 |

### Where it stands

Below the published figures for this benchmark, which sit between roughly 68%
and 89%. Two things make the comparison inexact in our favour and one in
theirs: this is one conversation of ten rather than all of them, and it is a
small cheap model rather than a large one — but they also ran on the domain
they were built for, and we did not.

### Read this before quoting the number

**It is measured outside where Noesis lives.** LoCoMo is two friends chatting
over months. Noesis is built for a developer working with a coding agent: the
extraction prompt says so, the salience filter is built to discard tool
traffic that does not exist here, and the memory types were chosen for
engineering work. This measures a port.

**The default prompt scores 8%, not 58%.** Run as shipped, extraction produced
**two** memories from nineteen sessions. The filter was not the cause — it
passed 419 turns out of 419, the whole conversation. The instructions were:
they ask for decisions, stack and project conventions, and ordinary
conversation contains none of those. The run above uses
`bench/prompt-general.txt` through `NOESIS_EXTRACT_PROMPT`, which exists as a
setting because of this measurement.

### What the failures say

Of 79 wrong answers outside the adversarial set, **63 were "I don't know"** —
the fact had never been extracted. Recall returned something for **every one
of the 199 questions**, so nothing was lost in search. The ceiling here is
extraction: 103 memories from 419 turns is a lot of compression, and the
detail that answers a specific question is usually what gets compressed away.

That is a real trade-off rather than a bug. Extracting more would raise this
number and put more noise in front of the agent at every session start, which
is the cost the product is actually built to avoid. Worth revisiting with a
measurement of recall precision on real transcripts, not with a guess.

**The adversarial score is the one to keep.** 93.6% means it declines a
question whose premise was never stated, instead of producing a fluent
invention. A memory tool that answers everything is worse than useless, and
this is the direct result of two decisions: the similarity floor on the vector
side, and dropping stopwords so an unrelated question can return nothing at
all.

## Running it

```sh
export GEMINI_API_KEY=...
curl -sL -o bench/locomo.json \
  https://raw.githubusercontent.com/snap-research/locomo/main/data/locomo10.json

HOME=/tmp/bench NOESIS_HOME=/tmp/bench/.noesis \
  NOESIS_EXTRACT_PROMPT="$(cat bench/prompt-general.txt)" \
  noesis daemon start

python3 bench/locomo.py --home /tmp/bench --conversations 1
```

The free Gemini tier rate-limits by the minute, so the harness runs serially
and backs off past the window. One conversation takes about fifteen minutes.
