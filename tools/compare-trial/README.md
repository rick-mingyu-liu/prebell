# compare-trial

**`run` without `--dry-run` calls a paid model. Nobody runs it before Rick
approves the spend.** Until it has run, the prompts are tested only against
fake replies.

The offline trial for watchlist report comparisons (design:
`docs/superpowers/specs/2026-12-29-watchlist-comparison-design.md`, section
10). It runs the production code in `prebell_core::track::compare` over real
10-Qs and 10-Ks kept in a folder outside the repository (1.2 to 2.6 MB each,
too large for fixtures). Nothing here touches the Worker, D1 or the site.

A native crate outside the workspace: its own `Cargo.lock` (started from
`tools/summary-trial`'s, same dependencies). Every command below starts with
`env -u CARGO_TARGET_DIR`, so it builds where cargo's config says: with no
config, into `tools/compare-trial/target/` (about 1.3 GB; delete it after a
run); on a machine whose checkout has a `.cargo/config.toml` above this
folder, into the build folder that file names. A `.cargo/config.toml` here
is not in the repository.

## Tests

CI does not run them. From `tools/compare-trial`:

```sh
env -u CARGO_TARGET_DIR cargo test
cargo fmt --check
```

They reach nothing outside this machine: EDGAR and the model are fakes.

## fetch

```sh
env -u CARGO_TARGET_DIR cargo run --release -- fetch --docs DIR \
    --ticker NVDA --ticker TSLA --since 2025-01-01
```

For each ticker (one of `crates/core/data/tracked.tsv`) it reads the
company's filing list on EDGAR and downloads the primary document of every
10-Q and 10-K filed on that date or later as `DIR/<TICKER>-<FORM>-<PERIOD>.htm`,
and keeps `DIR/manifest.json` (ticker, company, accession, form, period,
filed, url, file), written after each document.

- Requests carry PreBell's declared identity, as the Worker's do, one at a
  time and at most three a second.
- A 403 or 429 stops the run; what was downloaded stays, and a later run
  goes on from there. Any other failure is named, the run goes on, and the
  command ends with status 1.
- A file already in `DIR` is not downloaded again. One without a manifest
  entry gets it.
- A document is kept up to 6 MB, the Worker's cap.

`--submissions DIR2` makes no request: the filing lists are read from saved
files (`DIR2/sub-<CIK, 10 digits>.json`, EDGAR's submissions JSON), and only
documents already in `DIR` get an entry.

## brief

```sh
env -u CARGO_TARGET_DIR cargo run --release -- brief --docs DIR \
    [--only ACCESSION ...] [--json DIR2]
```

No model and no network. Every report of the manifest is read by the
Worker's text step and compared with its previous report as on the day it was
filed, the folder standing in for `tracked_filings`. Reports the folder lacks
are named as missing from the baseline, and a sentence they hold can then
count as new. For each comparison: each section's characters on both sides
(or `missing`), the units by section and kind (`notes` also
by its legal part and the rest), what the ceiling left out by section, the
brief's characters, and its writer call's cost. `--json` also writes each
brief as `DIR2/<TICKER>-<FORM>-<PERIOD>.json`. `--only` keeps the reports
with these accessions, and the total is theirs; the other reports still serve
as baselines. Characters of units are counted as the writer's prompt carries
them, labels included.

The two costs are different things:

- **Reserved** is what the priced client (`src/http.rs`) sets aside before
  the call: the request's bytes at 3 a token plus the longest reply the
  client allows (16,000 tokens). The reply's part is a hard bound. The
  prompt's part is a rule for counting tokens, not a measured count.
- **Expected** is an estimate: the prompt at 3 characters a token plus an
  assumed reply of 4,000 tokens. Nothing has been measured yet.

Both are for one writer call a comparison, without judge calls or second
tries.

## run

```sh
# The prompts, no call and no key.
env -u CARGO_TARGET_DIR cargo run --release -- run --docs DIR \
    [--only ACCESSION ...] --dry-run

# The trial (only after Rick approves the spend).
env -u CARGO_TARGET_DIR cargo run --release -- run --docs DIR --out OUT \
    --budget USD [--only ACCESSION ...] --dev-vars /path/to/.dev.vars
```

The Worker's own stages (`step::compare_tick`: brief, writer, code checks,
judge, verdicts), one message at a time, with in-memory stores filled from
`DIR` by the Worker's text step. No request goes to EDGAR. The models are the
Worker's defaults. Where the Worker leaves a retry to the next hourly
message, the tool goes on at once with a clock an hour later.

- **Budget.** `--budget` is required, above 0, with no default. Each call's
  worst case (see Reserved above) is set aside before it is sent, and a call
  that would pass the budget is refused, not sent. That ends the run: the
  comparison under way is reported as `pending`, the ones not begun are
  listed, and the command ends with status 1.
- **Ledger.** Each call is appended to `OUT/spend.jsonl`, and a later run with
  the same `OUT` starts from what it records. A ledger that cannot be read
  whole stops the run. A call whose usage cannot be read (an error, a reply
  that is not JSON) is settled at its worst case, never at 0, so errors can
  use up a budget with nothing billed. Only a call answered with 401 or 403
  is recorded at 0, with a note: it was refused before any token was read.
  It ends the run at once, with status 1, as reaching the budget does.
- **Keys** come from the environment or `--dev-vars FILE` (only
  `ANTHROPIC_API_KEY` and `DEEPSEEK_API_KEY` are kept). They stay in memory. Before the
  first model call `run` asks Anthropic's list of models (`GET /v1/models`,
  free) with the key. Any answer but 200 ends the command with status 1 and
  "the key was refused: http 401" (or "the key could not be checked: ..."
  for other failures), with nothing written to the ledger.

**`--writer-from DIR`** probes the judge alone: each comparison's writer reply
is the text of `DIR/<ACCESSION>.json`, exactly what the model would have
returned, and no writer call is sent or priced. The brief, the code checks,
the judge's calls and the ledger work as above. A comparison without a file
stops the command before any request. Where the Worker would ask the writer
again (a reply it cannot read, a judge that failed twice), the comparison ends
there as `pending` and says so. `report.md` says at its top that the writer
was canned and from where.

`OUT` gets:

- `report.md`, of this run (a later run with the same `OUT` replaces it):
  the totals, the refusals by code, the units the writer was given and those
  no point names, by section, and for each comparison its calls and measured
  cost and every point with its label, passages, refusals and verdict.
- `records.jsonl`: each comparison's record as the Worker stores it, its
  brief and the log line of each message, appended as it ends, over all runs.
- `spend.jsonl`: the ledger.
