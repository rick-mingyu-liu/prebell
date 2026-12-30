# compare-trial

**No command here calls a model yet, and none will before Rick approves the
spend.** The trial itself (`run`: the Worker's stages with real model calls)
is not built yet: it needs the brief stage of
`prebell_core::track::compare::step`. Until it has run, the prompts are
tested only against fake replies.

The offline trial for watchlist report comparisons (design:
`docs/superpowers/specs/2026-12-29-watchlist-comparison-design.md`, section
10). It runs the production code in `prebell_core::track::compare` over real
10-Qs and 10-Ks kept in a folder outside the repository (1.2 to 2.6 MB each,
too large for fixtures). Nothing here touches the Worker, D1 or the site.

A native crate outside the workspace: its own `Cargo.lock` (started from
`tools/summary-trial`'s, same dependencies) and its own `target/` (pinned by
`.cargo/config.toml`; `CARGO_TARGET_DIR` would still win, so every command
below starts with `env -u CARGO_TARGET_DIR`).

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
