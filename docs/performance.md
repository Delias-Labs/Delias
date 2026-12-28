# Performance

Delias runs beside your editor all day, so size and speed are requirements.

| | Budget | Measured |
|---|---|---|
| Binary size | < 20 MB | 13.3 MiB |
| Idle memory | < 30 MB | 20.9 MB |
| Cold start | < 100 ms | 12 ms |
| Local recall, p95 | < 50 ms | 36 ms |
| MCP tool call, p95 | < 50 ms | 37 ms |

The measurements date from 2026-12-02. They come from `bench/budgets.py` on an M-series laptop
with an encrypted store of 50,000 memories, all with vectors.

## What the numbers mean

**Recall** is a two-word query by keyword and by meaning together, as the hook on each message
asks it. The slowest queries contain a word that most memories have.

**An MCP tool call** is the same recall as a full round trip over stdio.

**Idle memory** is the daemon alone. The local search model runs in a child process that
starts on the first query and ends ten minutes after the last. It takes about 140 MB while it
runs, or about 190 MB right after it has embedded a large backlog.

## When recall is slower

- While the local model embeds a large backlog, a recall waits for the batch in progress. That
  can take up to about a second. After two seconds without a vector, recall answers by keyword
  alone.
- Stored conversations add work. With 51,585 passages beside 10,000 memories in one project,
  the store's part of a recall took 26 to 47 ms at p95. Beside 50,000 memories it went over the
  budget, at 52 ms.

## What CI checks

Every push checks the binary size, a looser ceiling on idle memory, and loose time limits on
the store's own queries. The limits are loose because CI machines are noisy. CI also checks the
query plans of the most used queries, which catches a full-table sort on any machine. Cold
start, embedding, and the MCP round trip are measured by hand.

[The benchmark log](../bench/README.md) has the runs behind these figures.
