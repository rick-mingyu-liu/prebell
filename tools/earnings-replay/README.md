# earnings-replay

Compares two builds of the earnings checker
(`prebell_core::earnings::extract`) on real press releases: what each accepts
when every line of every exhibit is quoted to it. It is how a change to
`verify_figure` or `from_reply` is shown to keep what the checker accepted
for a right reason and to add or drop only what it should (issue #94,
"Method that worked in #93"). No model is called and nothing is written
outside the work directory.

## What it does

For each saved exhibit, as the text the checker sees (`html_to_text`, cut at
`MAX_BYTES` as the fetch does):

- **Quotes**: every line, every sentence of a line, every fragment of a
  sentence that starts after a comma, and every line joined to the next one.
- **Amounts**: every number in the quote.
- **Claims**: GAAP and non-GAAP EPS in units; revenue, net income, operating
  and free cash flow in units, thousands, millions and billions; `negative`
  false and true.

Each goes through `from_reply`, and every acceptance is printed as one line:
exhibit, metric, scale, sign, amount, value, quote. The stored figures of the
published checks (the facts files) go through the same call, one `STORED`
line each: `same`, `DIFFERENT value …` or `REFUSED …`.

## Run

From the repository root. `WORK` defaults to `tools/earnings-replay/work`
(git-ignored). Keep it out of `/tmp`: a clean-up there once removed the
exhibits in the middle of a comparison.

```bash
# Once: the published checks' facts (live D1 and R2, read-only) and their
# exhibits (sec.gov). Add a failed run's exhibit as TICKER ACCESSION URL.
tools/earnings-replay/fetch.sh

# One side per checkout; each builds into its own directory.
tools/earnings-replay/replay.sh . branch
tools/earnings-replay/replay.sh ../.. main        # from a worktree: the main checkout

comm -3 tools/earnings-replay/work/out-main.txt tools/earnings-replay/work/out-branch.txt
```

`comm -3` prints what only main accepts at the margin and what only the
branch accepts indented. Read every such line: one only on main must be a
figure that was wrong to accept, one only on the branch must be right. Every
`STORED` line must read `same` on both sides.

A scoreboard of one side: per metric, how many acceptances give the
exhibit's published figure and how many give any other value (a figure the
checker would publish if a model quoted that line for that metric).

```bash
tools/earnings-replay/score.py tools/earnings-replay/work/out-branch.txt
tools/earnings-replay/score.py tools/earnings-replay/work/out-branch.txt --list eps_gaap_diluted
```

One quote by hand, against either side's build:

```bash
tools/earnings-replay/work/side-branch/target/release/probe TEXTFILE eps_gaap_diluted '$3.89' units 'Fully diluted EPS $3.89 $3.93 $17.95 $18.50'
tools/earnings-replay/work/side-branch/target/release/probe --html EXHIBIT.htm > TEXTFILE
```

## Limits

- It replays layouts the saved releases contain. A layout none of them has
  is found only by a reviewer who writes it (`probe`).
- An acceptance is a figure the checker would publish if a model quoted that
  line for that metric; most are lines no model would quote for it.
- The exhibits are read with PreBell's declared User-Agent, one at a time,
  as the generator reads them (Rick's go for fixtures, `docs/decisions.md`,
  2026-12-11).
