# summary-trial

The offline trial for watchlist summaries (design:
`docs/superpowers/specs/2026-12-12-watchlist-summaries-design.md`, section 8).
It runs the Worker's own step, `prebell_core::track::summary::summary_tick`
(the write, check, judge and verdict stages, one message at a time, over an
in-memory store holding the one filing), over the nine saved filing
documents in `crates/core/tests/fixtures/`: five late-filing notices
(`edgar_track_nt10q_*.htm`, Nvidia's of 2026-12-04 first) and four 8-K
documents (`edgar_track_8k_*.htm`). Each is read as the tracker reads it
(`notice::text`, then `notice::read` for a notice's Part III or `body::read`
for an 8-K's item text), so the model sees exactly what the Worker would
store. Nothing here touches the Worker, D1 or the site.

**It makes no model call until Rick approves the spend.** Until it has run,
the prompts are tested only against fake replies.

A native crate outside the workspace: its own `Cargo.lock` (started from
`tools/insight-trial`'s, same dependencies) and its own `target/` (pinned by
`.cargo/config.toml`; `CARGO_TARGET_DIR` would still win, so every command
below starts with `env -u CARGO_TARGET_DIR`).

## Spend

Every model call goes through `src/http.rs`, which reserves the call's worst
case (the prompt at about 3 characters a token plus the longest reply the
provider allows) and refuses a call that would pass `--budget` (USD, finite
and above 0, default 1.0). A call whose usage cannot be read (a network
error after it was sent, a body that is not JSON) is settled at that worst
case, never at 0. That is conservative on purpose, so a few errors (a bad
key, a 429 or 529) can use up a small budget with nothing billed: read
`OUT/spend.jsonl` (one line per call: model, role, tokens, USD; an error
shows 0 tokens and the reserved USD), and start a new `--out` or raise
`--budget` once the cause is fixed. The cap spans runs: each call is appended to `OUT/spend.jsonl` (time,
model, role, tokens, USD), and a later run with the same `--out` starts from
what that file records. When the cap is reached the tool stops, writes what it
has and exits with status 2. A model with no price in `src/http.rs` stops the
run before any call.

Keys are read from `--dev-vars PATH` (only `ANTHROPIC_API_KEY` and
`DEEPSEEK_API_KEY`) or the environment. They stay in memory and are never
printed or written. `--dry-run` reads no key.

## Commands

From `tools/summary-trial`:

```sh
# Build.
env -u CARGO_TARGET_DIR cargo build --release

# The prompts for every document, no call, no key.
env -u CARGO_TARGET_DIR cargo run --release -- --dry-run

# The trial (only after Rick approves the spend).
env -u CARGO_TARGET_DIR cargo run --release -- \
    --out out --dev-vars /path/to/crates/generator/.dev.vars --budget 1.0
```

Options: `--only SUBSTR` keeps the documents whose file name contains it (for
example `--only nvda`); `--writer` and `--judge` take `claude` (the default,
`claude::DEFAULT_MODEL`, effort low, as the Worker) or `deepseek`;
`--fixtures DIR` reads the documents from elsewhere.

## Output

- `OUT/report.md`: per document, the outcome (`passed`, `empty`, `refused`, or
  `pending` when the try did not finish), the model calls and their measured
  cost, and a table of every point the writer returned: its quote, the English
  and Chinese sentences, the code checks' refusals, the judge's verdict and
  whether it passed. A document whose stored text would be empty is listed
  with no call.
- `OUT/records.jsonl`: each try's full record, as the Worker stores it in
  `tracked_summaries.record` (appended across runs).
- `OUT/spend.jsonl`: the ledger.

The calls per document are those of the Worker's step: one writer call, one
judge call when a point passes the code checks, and one judge retry when the
judge's call fails or its reply cannot be read; a writer reply that cannot be
read starts a new try (9 calls at most, as on the Worker). The cap of the
Worker (`TRACK_SUMMARY_MONTHLY_CALLS`) is set out of the way here;
`--budget` binds.

The four notices of companies outside the watchlist (Car-Mart, Huckleberry.ai,
Mag Magna, Ocean Power) carry the registrant's name from the document in
place of a ticker (the step names a company it does not know by its ticker); each document's filing date is the date
signed in it.
