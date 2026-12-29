# Benchmarks

What was measured, the results, and the scripts to repeat the speed and LoCoMo runs.

| Question | Benchmark | Result |
|---|---|---|
| Does an agent follow a rule from a past chat? | [sde-bench](#sde-bench-rules-from-past-chats) | 2 corrections instead of 34, on 33 tasks |
| Does search find the right place in past sessions? | [recall-eval](#recall-eval-search-in-past-sessions) | 520 of 676 questions |
| Does memory help with everyday conversation? | [LoCoMo](#locomo-everyday-conversation) | F1 0.662, against 0.589 for plain search |
| Is it fast enough to run all day? | [Speed](#speed) | Recall in 36 ms at p95 |

The first two are closest to what Delias is for: rules and facts from work with coding agents.
LongMemEval was tried on six questions only, which is too few to report.

## sde-bench: rules from past chats

Each task is a bug in a real Python library. The obvious fix breaks a rule that the project
settled long ago, and a hidden test catches it. In 33 tasks the only record of the rule is a past
chat with a developer, stored among 140 unrelated chats. After each failed attempt the agent sees
the failing tests and tries again. That is one correction.

Claude Sonnet, one run per task, 28 December 2026:

| 33 tasks with a rule from a chat | Without memory | With Delias |
|---|---|---|
| Corrections, total | 34 | **2** |
| Solved at the first attempt | 3 | **31** |
| Cost of the agent | $5.43 | $4.63 |

- No task needed more corrections with Delias than without it.
- The cost leaves out the calls that wrote the memories.
- In 28 more tasks the rule is in the git history, which the agent can read without a memory.
  Delias does not help there: 1 correction against 0, at about $0.03 more per task.
- The setup differs from the published one, so the numbers do not compare with other published
  results. The agent ran outside the benchmark's container, and the tasks shared stores that
  held no commit messages.

## recall-eval: search in past sessions

[recall-eval](https://huggingface.co/datasets/huggingface/recall-eval) has 676 questions about
real sessions of coding agents, in English, Chinese, and Portuguese. A question counts as found
when one of the first eight passages comes from the right place. No model judges it.

| 27 December 2026 | Found, of 676 |
|---|---|
| BM25, as published with the benchmark | 444 |
| BM25 and a reranking model, as published | 510 |
| Delias | **520** |

Delias splits sessions into its own passages, so the comparison is approximate. Sixteen passages
instead of eight find 573, but make a reply about twice as long, so the default stays at eight.

## LoCoMo: everyday conversation

All ten conversations, 28 December 2026. Claude Haiku wrote the memories and Claude Sonnet
answered. The score is token-level F1, the benchmark's own metric, over the 1,529 questions that
have an answer.

| What the answering model was given | F1 | Text per question |
|---|---|---|
| Plain keyword search over the conversations | 0.589 | 5,300 characters |
| Memories from Delias | 0.594 | 3,700 characters |
| Memories and the stored conversations | **0.662** | 12,300 characters |

- Memories alone score the same as plain search here, with less text. The difference is within
  the error.
- Memories with the stored conversations beat both in all ten conversations, but the model also
  reads the most text.
- LoCoMo is everyday talk between two friends, and Delias is built for work with coding agents.
  The run used `prompt-general.txt` in place of the prompt that users have.
- Another 446 questions ask about something that was never said. The model answered "I don't
  know" to 57% of them with memories, 42% with memories and conversations, and 46% with plain
  search. Many of the other answers correct the question instead of accepting it.

### Running LoCoMo

`locomo.py` runs a simpler version of this: memories, with the conversation behind the top ones
as evidence. Its scores do not compare directly with the table.

The dataset is not in this repository, because its licence (CC BY-NC 4.0) does not allow
commercial use. Run these from the root of the repository:

```sh
mkdir -p target
curl -sL -o target/locomo.json \
  https://raw.githubusercontent.com/snap-research/locomo/main/data/locomo10.json

# For the daemon, which writes the memories, and for the script, which answers.
export GEMINI_API_KEY=...
# The judge is gpt-4o-mini by default, which this provider does not have.
export BENCH_JUDGE_MODEL=gemini-3.5-flash-lite

# A home, a key and a port of its own, and none of your own agent folders.
env -u CLAUDE_CONFIG_DIR -u CODEX_HOME \
  HOME=/tmp/bench DELIAS_HOME=/tmp/bench/.delias DELIAS_PORT=5790 \
  DELIAS_KEY_FILE=/tmp/bench/key \
  DELIAS_EXTRACT_PROMPT="$(cat bench/prompt-general.txt)" \
  delias daemon start
export DELIAS_URL=http://127.0.0.1:5790
# The conversations are dated 2023, before this store: they are read only after a yes.
curl -s -H 'content-type: application/json' -d '{"distil": true}' $DELIAS_URL/api/history

python3 bench/locomo.py --home /tmp/bench --conversations 1 --out target/locomo-results.json
python3 bench/score.py target/locomo-results.json
```

This calls a paid model for every question. `BENCH_BASE_URL`, `BENCH_API_KEY`, `BENCH_MODEL` and
`BENCH_JUDGE_MODEL` choose another one. `BENCH_WORKERS` sets how many questions run at once.

Answers are saved in `<out>.<conversation>.partial` as they come, and a second run with the same
`--out` continues from them. Delete those files after the store changes.

## Speed

[Performance](../docs/performance.md) has the current table and what each row means. To repeat it:

```sh
cargo build --release
python3 bench/budgets.py
```

The script needs the local search model in `~/.delias/models`, or a path in `--embed-model-dir`.
It works in a scratch home and calls no paid model. Embedding 50,000 memories is the slow part.
Set `DELIAS_BENCH_EXE` to measure another build on the same machine.

## Files

| File | What it is |
|---|---|
| `budgets.py` | Times size, memory, start, and recall on a store of 50,000 memories |
| `locomo.py` | Runs LoCoMo against a live daemon |
| `score.py` | Scores a results file of `locomo.py` |
| `prompt-general.txt` | The extraction prompt for everyday conversation, which LoCoMo needs |
| `gray-zone-pairs.tsv`, `prov_poisoned.json` | Test data that `src/extract/measure.rs` reads |

The scripts for sde-bench and recall-eval are not in this repository.
