# Watchlist summaries: design

Rick, 2026-12-11, asked what "the analysis of those docs" should be once the watchlist page was in
PR #96: "8-Ks and late notices (Recommended)". That option read: a short model-written summary in
English and Chinese for each 8-K and late-filing notice, every point tied to a quote that code
checks against the filing; shadow first; a monthly cap; the price confirmed before anything runs.

This document is the contract for the first pull request: the step, its checks, its storage, the
shadow stage and an offline trial tool. It ships switched off. Nothing in it shows model text to a
reader; that is a second pull request, after Rick has read real shadow output.

Builds on `docs/superpowers/specs/2026-12-11-watchlist-contract.md` (the tracker) and follows the
rulings made for mover insights (`docs/decisions.md`, 2026-11-13 to 2026-11-17).

## 1. What is summarised

- **Input, and nothing else:** the text the tracker already stored. For an `8-K` or `8-K/A`,
  `tracked_texts.body`. For an `NT 10-K` or `NT 10-Q`, `tracked_notices.reason`, with the fields
  code read from the form (late report, period end, Part II box, Part IV (3)) given to the writer
  as facts. No EDGAR request is made by this step. A filing with no stored text is never
  summarised.
- **Which filings:** those filed in the last `SUMMARY_DAYS` (45) days. Older ones keep their text
  and get no summary. When the switch first goes on, the filings already stored inside that
  window are summarised too, newest first, and count against the cap.
- **A cut text** (`body_cut` or `reason_cut`) is summarised as far as it goes; the writer is told
  the text is incomplete.

## 2. What a summary is

One to four **points**. Each point is:

| field | rule |
|---|---|
| `quote` | word for word from the stored text (`anchor::verify_quote`), 20 to 400 characters |
| `en` | one sentence, at most 240 characters, that says only what its quote says |
| `zh` | the same statement in Chinese, at most 120 characters |

Or **nothing**: the writer may answer that the text has nothing to summarise (it only points at
an exhibit), with a short reason. That is a valid outcome (`empty`), costs one call and is not
judged.

Rules every point must meet, checked by code before the judge sees it:

1. The quote is in the stored text, word for word.
2. Every number in `en` and in `zh` is in the point's quote (`numbers`), so a figure is never
   moved, rounded differently or invented. A date or a year may come from anywhere in the stored
   text.
3. Lengths as above; one line; no semicolons.
4. **Attribution.** Every point is the company's statement and says so: `en` names the company or
   "the filing" as the one saying it (says, said, states, reports, disclosed, according to the
   filing); `zh` likewise (称, 表示, 披露, 文件显示). This is how the 2026-11-17 ruling ("a claim
   about a named person … only when attributed") is met for every point, including one that
   names a person in connection with an investigation. PreBell asserts nothing itself.
5. No advice, rating or prediction wording (`insight::check::refused_wording`, analyst
   comparisons refused), in either language. The site is not investment advice.
6. `zh` has Chinese text; figures use 万 and 亿, not 百万.
7. No two points share a quote.

A point that fails a check is dropped. Nothing is rewritten in this version (a rewrite call is a
follow-up if the shadow stage shows many refusals).

## 3. The judge

One call per filing, over the points that passed the checks, with the stored text. The judge
reads each point and answers, per point: is `en` fully supported by its quote alone, with nothing
added; does `zh` say the same thing as `en`; and three flags (advice or rating; prediction; a
claim about a named person that is not attributed to the filing). A point passes only with
supported, faithful and no flag. **The judge only removes points; it never edits one.** A point
refused in either language is dropped in both.

The judge's reply is read strictly (`complete_json_strict`): text after its JSON is an error,
because the judge is the last check. An unreadable judge reply is retried once.

Writer and judge are Claude (`claude::DEFAULT_MODEL`, effort low) unless
`TRACK_SUMMARY_WRITER_PROVIDER` / `TRACK_SUMMARY_JUDGE_PROVIDER` say `deepseek` (Rick's ruling of
2026-11-17 chose Claude as judge for insights; the same default here).

The prompts carry invented examples only, never text from a real filing. Each prompt has a
version string (`summary-writer/v1`, `summary-judge/v1`) stored with every result.

## 4. Outcomes

`tracked_summaries.state`:

| state | meaning |
|---|---|
| `pending` | a try was started and did not finish (the row exists so tries are counted) |
| `passed` | at least one point passed the checks and the judge; `points` holds them |
| `empty` | the writer said there is nothing to summarise |
| `refused` | points were written and none passed |
| `failed` | given up after `MAX_ATTEMPTS` (3) tries that did not finish |

Every row keeps a `record` (JSON): what the writer returned, each point's refusals by code, the
judge's verdict per point, the prompt versions, the models and the calls made. In shadow this
record is what Rick reads; nothing reaches the site.

## 5. Calls and the cap

- Per try: one writer call and one judge call (no judge call when `empty` or when no point
  passes the checks), plus at most one judge retry: three at most. A try that does not finish (a
  failed call, an unreadable writer reply, the judge unreadable twice) leaves the filing `pending`
  and a later message tries again from the writer, so a filing can cost up to nine calls before
  it is given up after three tries.
- `TRACK_SUMMARY_MONTHLY_CALLS` (default 60) model calls per ET calendar month, each claimed in
  kv `track_summary_calls:<YYYY-MM>` **before** it is made. A filing is started only with two
  calls left. At the cap the step does nothing until next month and raises one warn alert
  `track-summary-cap:<YYYY-MM>`.
- A try is recorded (`attempts`) before the writer call, as the tracker does for a document
  read, so a killed invocation is counted. After 3 the filing is `failed` with one alert
  `track-summary-failed:<accession>`.
- Expected volume: the four companies stored 24 8-K texts and one notice over 120 days, about 6
  filings a month, so about 12 calls a month and about 20 for the backlog at switch-on. At the
  mover-insight trial's measured $0.008 to $0.02 a call that is $0.10 to $0.25 a month. The
  trial tool below measures the real figure for these prompts; until it has run, this is an
  estimate.

## 6. When it runs

- `TRACK_SUMMARY_MODE`: unset or `off` (nothing runs: no message, no read, no model call),
  `shadow` (as below). Anything else is a config error, alerted once a day (`config:track-summary`).
  There is no `on` in this pull request. It ships unset. Turning it to `shadow` is Rick's call.
- Job `track:summary` on the existing `prebell-insight` queue (one message at a time, so a model
  call never runs beside the briefs or beside another model call). No new queue, cron or secret:
  it uses `ANTHROPIC_API_KEY`, already set for insights.
- Queued by `track:check`, in shadow mode only, when that check read a document, or when no
  `track:summary` message was queued in the last 60 minutes (kv `track_summary_queued`), so a
  backlog and retries drain without a cron.
- One message does one filing: a late notice before an 8-K, then newest first. When it finishes
  one and another is waiting, it queues one more message.
- Needs migration `0011_tracked_summaries.sql`. Before it is applied the step logs "tables
  missing (apply migration 0011); skipped" and does nothing, as the tracker does for 0010.
- Budget per message: at most 3 model calls and about 10 D1 queries. No EDGAR, no R2.

## 7. Storage

```sql
CREATE TABLE tracked_summaries (
  accession TEXT PRIMARY KEY,
  ticker TEXT NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('pending','passed','empty','refused','failed')),
  attempts INTEGER NOT NULL DEFAULT 0,
  calls INTEGER NOT NULL DEFAULT 0,
  points TEXT,             -- JSON array of {quote, en, zh}; only when passed
  record TEXT NOT NULL,    -- JSON, section 4
  writer_version TEXT NOT NULL,
  judge_version TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
```

The site does not read this table in this pull request.

## 8. The trial tool

`tools/summary-trial`, a native crate outside the workspace, modelled on `tools/insight-trial`:
it runs the production code in `prebell_core::track::summary` over saved filing documents (the
nine real fixtures: five late notices, four 8-Ks, Nvidia's notice of 2026-12-04 first), with real
model calls, and writes a report: every point with its quote, the refusals by code, the judge's
verdicts, the calls and the measured cost per filing. Every call goes through a priced client
that refuses a call past `--budget` (USD, default 1.0), and spend is appended to `OUT/spend.jsonl`
so the cap spans runs. Keys are read from `--dev-vars` or the environment, kept in memory, never
printed. **It makes no call until Rick approves the spend.** Until it has run, the prompts are
tested only against fake replies and are unproven.

## 9. Not in this pull request

Showing summaries on the page (the second pull request, after the shadow stage); a rewrite call;
summaries of 10-Q or 10-K text (Rick did not choose it); exhibits; an `on` mode.

## 10. Decisions that are Rick's

1. The spend: the trial's budget and the monthly cap (asked once, with the trial tool ready).
2. Turning `TRACK_SUMMARY_MODE` to `shadow`.
3. After the shadow stage: whether summaries are shown, and that they then publish with no human
   reading each one.
