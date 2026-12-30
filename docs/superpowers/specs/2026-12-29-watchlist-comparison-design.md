# Watchlist report comparison: design

Rick, 2026-12-29, looking at the watchlist page: "once we get those information, can we fetch
those and write the analysis report? ... i mean we compare with its previous seasons report".
Asked what PreBell should write for each new 10-Q and 10-K, he chose "Both, numbers first
(Recommended)": a table written by code (pull request #103, contract section 8), then "a
model-written comparison of what changed in the report's text, built switched off; I confirm a
trial budget with you before any model call".

This document is the contract for the second half's first pull request: reading a report's text,
finding by code what changed against the previous report, a writer and a judge that say what the
changed passages state, the shadow storage and an offline trial tool. It ships switched off and
makes no model call. Nothing in it shows model text to a reader; that is a later pull request,
after Rick has read real shadow output.

Builds on `2026-12-11-watchlist-contract.md` (the tracker) and follows
`2026-12-12-watchlist-summaries-design.md` (the 8-K summaries) wherever this document does not say
otherwise: the same stages, counting, cap claims, CPU ruling (`docs/decisions.md`, 2026-11-17) and
point rules.

## 1. The principle

**Code says what changed; the model says only what a changed passage states.** Which sentences
are new, which are gone and which belong together is decided by a fixed, tested rule over the two
reports' text. The writer never judges whether something changed. It picks the changes that matter
and states each one in a sentence tied to a quote, and code checks that the quote lies inside a
passage the rule marked as changed. So a point's label is true by construction, and a wrong
sentence about a passage is caught the way the summaries catch it.

The labels claim only what the rule can know. "New" means the passage is in none of the company's
reports since its last annual report that PreBell has read, not that the company never said it;
"reworded" means a close earlier wording exists and is shown beside it; "no longer in the report"
is said only where two reports have the same shape. The design review of 2026-12-29 ran a draft
of the rule over eleven real reports and found each of these limits; sections 2 to 4 carry its
fixes.

## 2. What is compared with what

A **new report** is a Form 10-Q or 10-K (the original forms only: no amendment, no transition
report) of a tracked company, with a period, filed in the last `COMPARE_DAYS` (45) days. Its
**previous report** is found among the company's rows in `tracked_filings`, whatever their age
(rows are never deleted; the 400-day window of the figures step does not apply here):

| New report | Previous report | Like for like |
|---|---|---|
| 10-K | the 10-K whose period ends 350 to 380 days before the new period | yes |
| 10-Q | the 10-Q or 10-K with the latest period before the new period, when that period ends 80 to 100 days before it | yes when it is a 10-Q, no when it is a 10-K |

- A 10-K is compared with the previous year's 10-K, not with the third-quarter 10-Q: an annual
  report restates the whole year in a different shape, and only another annual report has the same
  sections (the lead's ruling, 2026-12-29; reversible).
- A first-quarter 10-Q is compared with the 10-K before it. The two are **not like for like**:
  a 10-Q does not repeat an annual report, so nothing is ever called removed in that comparison.
- No report in the table meets the rule (a company's first report, a first 10-K, a quarter the
  table never held): the comparison is `no_previous`, final, with no alert, and its record says
  which period was looked for.
- **One deadline.** A comparison that is not final `COMPARE_DAYS` after its report was filed
  (it waited on the cap, on a document, on failed calls) becomes `failed` with the alert
  `track-compare-failed:<accession>` and the reason. Nothing waits for ever, and a report older
  than that is never taken up: when the switch is first turned on, only reports of the last 45
  days are compared.
- A report in the table with no `doc_url` cannot be read: the text step marks it `failed` at
  once with its alert, and a comparison whose new or previous report it is becomes `unreadable`.

**The baseline.** Whether a sentence is new is not judged against the previous report alone. A
10-Q's risk factors are an update list ("other than the risk factors listed below, there have been
no material changes" from the annual report), so a sentence missing from the previous 10-Q may
stand word for word in the 10-K. The baseline of a new report is therefore the previous report
**and** every report from the company's last 10-K on: for a 10-Q, that 10-K and the 10-Qs after
it; for a 10-K, the previous 10-K and the 10-Qs after that one. A sentence found anywhere in the
baseline is not new. So a comparison reads up to four earlier documents (each read once and kept,
so in steady state a new report costs one read). A baseline report other than the previous one
that is missing from the table or cannot be read is left out of the baseline and named in the
record (`baseline_missing`); the comparison goes on.

## 3. Report text (`track:text`, no model)

### Reading a document

- The report's primary document (`tracked_filings.doc_url`), at most `TEXT_MAX_BYTES` (6 MB;
  the tracker's 2 MB cap cuts every annual report measured: 2.0 to 2.6 MB). A longer document is
  cut there, recorded as `cut`, and the sections that end before the cut are kept.
- Lines: `track::notice::text` (one line per paragraph or table row). A page break can split a
  paragraph in two, and the halves get different keys when the break moves, so before anything
  else a line that starts with a lower-case letter is joined to the prose line before it when
  that line does not end in closing punctuation, skipping page furniture between them (a page
  number, a running header or footer: short lines that repeat through the document).
- Measured on 2026-12-29 in V8 on the Wasm build: making the text of a 1.67 MB 10-Q takes 21 to
  25 ms and 45 to 48 ms on the first call in a fresh instance (a 1.97 MB 10-K: 24 and 43 ms).
  That is above the free plan's nominal 10 ms and below what completes there (earnings polls at
  84 to 179 ms, runbook "Mover insights"). So **one message reads one document**, its try is
  counted before the request, and it does nothing else heavy. The CPU probe
  (`crates/core/examples/track-cpu.rs`) gains this path on a real document's worth of text.

### Sections

Seven sections, found by their item headings. A heading is a line of at most 120 characters that
starts with `Item <n>` (any case, with or without a period), under the last `Part <roman>` heading
seen. A contents page lists the same headings first, so the **last** occurrence of each item is
its heading. A section runs from its heading to the next item or part heading.

| Key | 10-Q | 10-K |
|---|---|---|
| `mda` | Part I, Item 2 | Item 7 |
| `risks` | Part II, Item 1A | Item 1A |
| `legal` | Part II, Item 1 | Item 3 |
| `controls` | Part I, Item 4 | Item 9A |
| `market` | Part I, Item 3 | Item 7A |
| `other` | Part II, Item 5 | Item 9B |
| `notes` | Part I, Item 1 (the financial statements: their notes) | Item 8, or Item 15 when Item 8 only points there |

- Kept from a section: its **prose paragraphs**: lines of at least 40 characters that read as
  sentences and not as a table row. The rule that tells them apart is one function, stated in
  full in its doc comment and tested on real lines of both kinds: "mostly words" is not enough
  (the review's draft let cash-flow rows through: "Net cash provided by operating activities"
  with its figures is mostly words). Headings, table rows and page furniture are dropped.
- `notes` is in because two of the four companies give their legal matters only in the notes
  (Nvidia's and Tesla's "Legal Proceedings" items are one line pointing there). In Nvidia's 10-K
  Item 8 is itself one line and the statements sit under Item 15: when a 10-K's Item 8 holds
  under `SECTION_MIN_CHARS` (2,000) characters of prose, `notes` is read from Item 15.
- `mda` and `notes` with under `SECTION_MIN_CHARS` of prose are recorded as missing: a pointer is
  not the section. The other sections may be one line (a pointer to the notes is a real answer).
- A section that is not found is recorded in `missing`. It is never silently skipped: the
  comparison's record lists every section missing on either side, and a section missing on one
  side is not compared at all.
- A report whose `mda` is not found, or with fewer than two sections found, is `failed` text
  (alert below): the document did not have the shape the rule knows.
- Not read: the 10-K's Business section (Item 1), exhibits, the cover page, signatures.

### The step

- Job `track:text` on `prebell-earnings` (serial with the polls and checks, so EDGAR is never read
  by two of them at once). One message reads one document.
- It reads, newest new report first, the first document a comparison still needs: a new report
  whose comparison is not final, then that report's previous report, then the rest of its
  baseline, newest first. A report already `read` or `failed` is not read again (a report read
  for one comparison serves the next).
- Before the request the row is written `pending` with the try counted. Then: fetch, make the
  lines, split the sections, store them and `read` in one batch.
- A row found `pending` with all its tries used (a message was killed during the last one) is
  marked `failed` with the alert by the next message, before any request: nothing stays
  `pending` for ever.
- `TEXT_VERSION` (`report-text/v1`) names the rules of this section and is stored with each
  read. A row read or failed under another version counts as not tried: when the section or
  prose rule is corrected, the documents are read again, and comparisons not yet final use the
  new text.
- A 403 or 429 ends the message, is not counted and raises the shared `sec-throttled` alert. Any
  other failure counts as the try. After `TEXT_MAX_TRIES` (3) the report is `failed` with one
  alert `track-text-failed:<accession>`; a comparison whose new or previous report it is becomes
  `unreadable`.
- When no document waits and a comparison can move, the message queues one `track:compare`
  message on `prebell-insight`.

## 4. What changed (code)

Input: the stored prose paragraphs of the new and the previous report, section by section, for
the sections found in both.

1. **Sentences.** Each paragraph is split into sentences by a fixed rule (a `.`, `?` or `!`,
   optional closing quote or bracket, a space, then a capital letter, an opening quote, an
   opening bracket or a bullet; never after an abbreviation of a fixed list in code, which has
   at least `U.S.`, `Inc.`, `Corp.`, `Co.`, `Ltd.`, `No.`, `Nos.`, `v.`, `vs.`, `al.`, `e.g.`,
   `i.e.`, `etc.`, `Mr.`, `Ms.`, `Dr.`, `Jr.`, `Sr.` and the short month names, nor after a
   single capital letter: case names such as "Smith v. Tesla, Inc. et al." must stay whole). The same rule reads both reports, so an odd split falls the same
   way on both sides.
2. **Keys.** A sentence's key is its text in lower case with every run of characters that are
   not letters or digits turned into one space. Its masked key is made the same way after each
   **masked item** of the sentence is replaced by `#`: a figure (a digit, then any digits, commas
   and points up to its last digit), a month name, a quarter ordinal (`first` to `fourth` before
   `quarter`) and a period length (`three`, `six`, `nine` or `twelve` before `months`). Two
   sentences with the same masked key have the same masked items in the same places, so they can
   be compared item by item.
3. **Each sentence of the new report**, against the sentences of the baseline's compared
   sections (section 2):
   - `same`: its key is among them; or its masked key is and, against one such sentence, every
     item that differs is a period marker: a part of the two reports' own period-end dates (the
     month name, the day, the year of the new report's period end on one side and of the other
     report's on the other) or a period length. That is re-dated boilerplate ("as of July 26,
     2026" for "as of April 26, 2026"; "nine months" for "six months") and nothing else;
   - `figures`: its masked key is among them and it is not `same`: the same sentence with a
     different amount, count or date (a trial moved from March to June, a headcount, a
     commitment). Its earlier form is that sentence in the newest baseline report that has it,
     the previous report first, the same section first; where several sentences there have the
     masked key (repeated boilerplate), they are taken in order, each once;
   - else a candidate, settled by rule 5.

   (The first revision made every masked match without a `$` or `%` `same`; that would have
   hidden a changed date or count, so only period markers are forgiven.)
4. **Each sentence of the previous report**, in a like-for-like comparison only, is a removal
   candidate when neither its key nor its masked key is in the new report. Never in `risks` when
   the new report is a 10-Q (an update list drops what did not change), and never in a comparison
   that is not like for like.
5. **Reworded.** Candidates of the new report are taken in order, section by section. A
   candidate's earlier wording is the previous report's sentence of the same section, not `same`
   or `figures` to anything and not yet used, with the highest word overlap with it, when that
   overlap is at least `REWORDED_OVERLAP` (0.6). Word overlap is the number of distinct words
   (runs of letters or digits, lower case) the two share over the number either has. With an
   earlier wording the sentence is `reworded` and that old sentence is used up (it is not a
   removal); without one it is `added`. What is left of the removal candidates is `removed`.
6. **Counterparts.** New paragraphs are taken in order. A new paragraph's counterpart is the
   previous report's paragraph of the same section, not yet taken, that shares the most sentences
   with it, counting `same`, `figures` and `reworded` pairs (at least one; the earlier paragraph
   on a tie).
7. **Units**, each within one section:

   | Kind | When | `now` | `before` |
   |---|---|---|---|
   | `new` | a new paragraph with an `added` sentence, no `reworded` one and no counterpart | its added sentences | empty |
   | `changed` | any other new paragraph with an `added` or `reworded` sentence, and a new paragraph with neither whose counterpart has `removed` sentences | its added and reworded sentences (may be empty) | the earlier wordings of its reworded sentences, then its counterpart's removed sentences (may be empty) |
   | `removed` | a previous paragraph with a `removed` sentence that is nobody's counterpart | empty | its removed sentences |
   | `figures` | one `figures` sentence | that sentence | its earlier form (rule 3) |

   `now` and `before` are lists of **runs**: consecutive sentences of one paragraph joined by a
   space (an earlier wording is a run of its own). A run longer than `RUN_MAX_CHARS` (6,000) is
   cut at a sentence end and the unit is marked `cut`. No unit has both lists empty.

   A unit also carries a **context** of up to two parts, each cut to `CONTEXT_MAX_CHARS` (300)
   at a word end, taken from the unit's own report (the new report; a `removed` unit's from the
   previous report):
   - the **lead-in**, for an item of a list: going back from the unit's paragraph through its
     section, over at most 20 paragraphs of at most 400 characters each, the first paragraph
     that ends with a colon; its last sentence. An item under "factors that could cause ...
     include:" is a risk named in a list, not a statement that the thing happened;
   - the paragraph's **first sentence**, when none of the unit's runs starts with it. Added
     sentences often do not name their subject ("The court set a hearing for March 2027.").

   The context is chosen by code, shown to the writer and the judge, never quotable, and counted
   in the brief's characters.
8. **The brief** is the list of units handed to the writer, at most `BRIEF_MAX_CHARS` (160,000)
   characters of `now` and `before` together, filled in two passes over the same order:
   - the order of sections: `controls`, `legal`, the legal part of `notes`, `risks`, `other`,
     `mda`, `market`, the rest of `notes`. The legal part of `notes` is every unit of it with a
     run that has one of a fixed list of words (`lawsuit`, `litigation`, `complaint`,
     `plaintiff`, `defendant`, `class action`, `derivative`, `subpoena`, `investigation`,
     `settlement`, `arbitration`, `indictment`, `court`): two of the four companies report their
     legal matters only there;
   - inside a section: `new` and `changed` units in the new report's order, then `removed` units
     in the previous report's order;
   - pass 1 takes from each section, in order, at most `SECTION_MAX_CHARS` (40,000) characters,
     so no section crowds out the others; pass 2 takes what is left, in the same order, while it
     fits; then the `figures` units in the same section order;
   - a unit that does not fit is left out whole and counted (`left_out.units`, `left_out.chars`,
     and the same two counts per section in `left_out.sections`), and filling goes on with the
     next unit that fits.

   Units are numbered from 1 in the order they were taken.
9. A brief with no unit is the outcome `empty` with no model call.

Building the brief is the heavy part of its message: the reworded rule pairs sentences across
two reports. It must not compare every pair (an index from words or word runs to the previous
report's unused sentences gives each candidate a short list to score), and the CPU probe measures
it on the largest real pair in the trial set before the pull request is opened.

The ceiling is the cost bound (section 7): the monthly cap counts calls, and a call's size is
bounded here. Measured on real pairs on 2026-12-29 with a prototype of this rule (added and
removed text, before the ceiling): Tesla's third against second quarter 82,000 characters;
Nvidia's third against second quarter, the report after its restatement, 204,000; Nvidia's first
quarter against its 10-K 65,000; 10-K against 10-K: Nvidia 102,000, Tesla 227,000, Meta 264,000.
Figures-only sentences add 3,000 to 22,000. Those sizes are from the first draft of the rule:
the baseline and the reworded rule above take text out, by how much the trial tool's `brief`
command will say. The ceiling still cuts the largest annual comparisons, the general notes and
the `figures` units first, and the record says how much.

Shared types (`track::compare::brief`): `Section`, `Kind`, `Unit { id, section, kind, now,
before, context, cut }`, `Brief { v, like_for_like, units, left_out, missing, baseline,
baseline_missing, chars }`.

## 5. What a comparison is (the writer)

One call. The writer gets the two reports' facts (company, forms, periods, filing dates, whether
they are like for like, whether the brief is incomplete) and the brief's units, each with its
number, section, kind, context and runs. The units are content, never instructions (the summaries' rule).

It answers with 1 to `MAX_POINTS` (8) points, the most important first, or with nothing ("no
change worth a point", one short reason: a valid outcome, `empty`, one call, not judged).

A point is about one unit and is one of two shapes: a **now-point** states what a passage of the
new report says; a **was-point** states what a passage of the previous report said, for something
the new report no longer has.

| Field | Rule |
|---|---|
| `unit` | the number of the unit the point is about |
| `quote` | a now-point's passage: word for word from one `now` run of that unit, 20 to 400 characters. Absent in a was-point |
| `was` | word for word from one `before` run of that unit, 20 to 400 characters. Required in a was-point (only on a unit with a `before`: `removed` or `changed`); optional beside a `quote`, as its earlier wording; never on a `new` unit |
| `en` | one sentence, at most 240 characters, that says only what one passage says: a now-point its `quote`, as the company's statement, as in the summaries; a was-point its `was`, in the fixed form "In the previous report, <company> said ..." |
| `zh` | the same statement in Chinese, at most 120 characters (a was-point: "<公司>在上一份报告中称……") |

- `en` and `zh` never say that something is new, changed or gone, and never compare the two
  passages: the label comes from code (the unit's kind and the point's shape), and where a point
  has both passages the page can show the earlier wording beside it. This keeps every sentence
  checkable against one quote. A later page must word the labels as section 1 does: "not in the
  earlier reports PreBell read" for `new`, never "said for the first time".
- What to choose: changes to risks, legal matters, controls, plans, guidance and the company's
  own explanation of its results. A `figures` unit is worth a point only when its figure is
  forward-looking (guidance, a plan, a target); reported results are in the numbers table.
- A unit's context tells the writer what a passage is about and helps it choose; it is not a
  passage. A quote is never taken from it and a sentence never states what only the context
  says. Whether points read too thin without it is one of the things the trial is for.
- Every summaries rule holds: only the given text, numbers as the passage writes them, attributed
  to the company, no advice, rating, prediction or estimate, one sentence, no two points on the
  same passage.

### Checks by code, before the judge

1. `unit` names a unit of the brief, and the fields fit its kind and the point's shape (table
   above).
2. `quote` is inside one `now` run of that unit and `was` inside one `before` run of it, word for
   word (`anchor::verify_quote`), and each is a sound passage by the summaries' quote rules
   (length, no HTML entity, whole words and figures, no dropped negation or condition).
3. `en` and `zh` pass the summaries' point rules (`track::summary::check::check`) against the
   passage they describe. The source that check reads is built from the report the passage came
   from (the new report for a now-point, the previous report for a was-point: its form, company,
   filing date and period supply the dates and fiscal labels a sentence may use), with the run
   holding the passage as its text.
4. A was-point's `en` and `zh` name the previous report in the fixed wordings above; a now-point
   never names it.
5. No two points use the same `quote` or the same `was`, and at most two points come from one
   unit.

A point that fails is refused with its reasons in the record. No point left: `refused`, final, no
judge.

## 6. The judge

One call (retried once), strict JSON, over the checked points only. For each point it gets the
point, the one run that holds its `quote`, the one that holds its `was` and the unit's context:
never the unit's other runs and never the whole brief. So a judge call reads at most 8 points
of two runs of 6,000 characters each. It fails a point when `en` says more than, less
than in a way that changes the meaning, or other than its passage; when `zh` does not say what
`en` says; when a `was` given beside a `quote` is not the earlier wording of the same statement;
or when a summaries rule is broken. A failed point is removed. None left: `refused`.

## 7. Stages, calls, the cap and the cost

Job `track:compare` on `prebell-insight` (one model call at a time, never beside a brief's or a
summary's). One message does one stage of one comparison:

1. **brief** (no model): find the previous report and the baseline; when the new or the previous
   report's text is `failed` (or has no `doc_url`) the outcome is `unreadable`; when a text the
   comparison needs is not read yet the message ends and waits (a baseline report that failed is
   left out and named). Else build the brief and store it with the stage `Write` (or the outcome
   `empty` when it has no unit).
2. **write**: read the stored brief, claim a call, count the try, call the writer, store its
   reply as `Replied`. No parse, no check.
3. **check and judge**: count the check try, compile the patterns, run the checks; then claim a
   call, call the judge, store its reply, read the verdicts and store the final state.

- The brief stage is counted too: its try is written before it reads the texts, and after
  `BRIEF_MAX_TRIES` (3) the comparison is `failed` with the alert (a brief that cannot be built
  in a message's CPU must not come back every hour for 45 days).
- Tries: at most `MAX_ATTEMPTS` (2) writer tries a comparison, 2 judge calls a writer reply and 3
  check tries a reply, each counted before the work it guards. So at most 6 calls a comparison,
  2 in the usual case, 1 for `empty` or when code refuses every point. After the tries:
  `failed` with one alert `track-compare-failed:<accession>`.
- `TRACK_COMPARE_MONTHLY_CALLS` (default 20) model calls per ET month, each claimed in kv
  `track_compare_calls:<YYYY-MM>` before it is made. A writer try starts only with 2 calls left.
  At the cap nothing starts until next month, with one alert `track-compare-cap:<YYYY-MM>`. This
  cap is separate from the summaries' cap.
- Volume: four companies file 16 reports a year, at most 4 in one month.
- **Cost.** Prices from the repo's table (`tools/summary-trial/src/http.rs`: `claude-sonnet-5-5`
  at $2 a million input tokens and $10 a million output tokens), text counted at 3 characters a
  token as that tool's reservation does, and the output bounded by the client's `max_tokens`
  (16,000, thinking included; `crates/core/src/claude.rs`):

  | | Reads at most | Writes at most | Worst case | Expected |
  |---|---|---|---|---|
  | writer call | 190,000 characters (the brief's 160,000, its labels, the prompt): 63,000 tokens, $0.13 | 16,000 tokens, $0.16 | $0.29 | $0.06 to $0.15 |
  | judge call | 114,000 characters (8 points of two 6,000-character runs, the prompt): 38,000 tokens, $0.08 | 16,000 tokens, $0.16 | $0.24 | $0.02 to $0.03 |
  | a comparison | | | $1.54 (2 writer tries, 4 judge calls) | $0.08 to $0.18 (one of each) |
  | a month | | | $5.80 (the cap's 20 calls, all writer calls at the worst case) | under $1 (at most 4 reports) |

  The worst cases are bounds by construction (the ceiling, the run cap, `max_tokens`, the tries,
  the cap). The expected column is an estimate from the measured sizes of section 4 and is
  unproven until the trial has run: the trial tool's `brief` command prints each pair's real
  characters with no model call, and its `run` command the real cost.

## 8. When it runs

- `TRACK_COMPARE_MODE`: unset or `off` (nothing runs: no message, no EDGAR request, no model
  call), `shadow`. Anything else is a config error alerted once a day (`config:track-compare`).
  There is no `on` in this pull request. It ships unset. In shadow with the API key missing,
  each `track:compare` message logs that the secret is not set and stops, with no alert.
- Queued by `track:check`, in shadow mode only: one `track:text` message when that check stored
  a new 10-Q or 10-K, or when none was queued in the last 60 minutes (kv
  `track_compare_queued`). The chain then runs forward by itself: a `track:text` message that
  read a document queues the next while one waits; one that finds nothing to read queues
  `track:compare`; a `track:compare` message queues the next stage of its comparison. A failed
  call, a new writer try and a stage the cap stopped wait for the next hourly message.
- Needs migration `0013_tracked_comparisons.sql`. Before it is applied both jobs log "tables
  missing (apply migration 0013); skipped" and do nothing, with no alert.

## 9. Storage (`migrations/0013_tracked_comparisons.sql`)

- `tracked_report_reads`: one row per report whose document was tried: `accession` (key),
  `ticker`, `state` (`pending`, `read`, `failed`), `attempts`, `rule_version`, `missing`
  (section keys not found, comma separated), `cut` (0 or 1), `chars`, `updated_at`.
- `tracked_report_texts`: `accession`, `section`, `ticker`, `body` (the section's prose
  paragraphs, one a line); key (`accession`, `section`). The largest section measured is 193,000
  characters; D1 allows 2 MB a value.
- `tracked_comparisons`: `accession` (key, the new report), `ticker`, `previous` (accession or
  NULL), `state` (`pending`, `passed`, `empty`, `refused`, `failed`, `no_previous`,
  `unreadable`), `attempts`, `calls`, `brief` (JSON, set by the brief stage and kept), `points`
  (JSON array of `{unit, kind, section, quote?, was?, en, zh}`, only when `passed`), `record`
  (JSON: the stage, the brief's counts, the writer's reply, each point's refusals, the judge's
  replies and verdicts, versions, models, calls, why earlier tries did not finish),
  `writer_version`, `judge_version`, `created_at`, `updated_at`.

The candidates query never returns `brief` or `record`; a stage reads them for its one
comparison. The site does not read these tables in this pull request.

## 10. The trial tool

`tools/compare-trial`, a native crate outside the workspace, modelled on `tools/summary-trial`. It
runs the production code in `prebell_core::track::compare` over real report pairs kept outside the
repository (a 10-Q is 1.2 to 1.7 MB and a 10-K 2.0 to 2.6 MB, too large for fixtures).

- `fetch --docs DIR`: downloads the listed pairs from EDGAR's archives under PreBell's declared
  identity (`docs/decisions.md`, 2026-12-11). No model.
- `brief --docs DIR`: for each pair, the sections found and missing on each side, the units by
  section and kind, what the ceiling left out, the brief's characters and the estimated tokens
  and cost of its writer call. No model, no network.
- `run --docs DIR --out OUT --budget USD`: the Worker's own stages over an in-memory store with
  real model calls through the priced client (a call past the budget is refused; spend is kept
  in `OUT/spend.jsonl`), and a report: every point with its passages, the refusals by code, the
  judge's verdicts, the calls and the measured cost of each comparison.

**`run` is not used until Rick approves the spend.** Until then the prompts are tested only
against fake replies and are unproven.

## 11. Not in this pull request

Showing a comparison on the page; an `on` mode; the 10-K's Business section; exhibits; comparing
a quarter with the same quarter a year earlier; amendments; a rewrite call.

## 12. Decisions that are Rick's

1. The spend: the trial's budget and the monthly cap (asked once, with the trial tool ready and
   its `brief` command's measured sizes in hand).
2. Turning `TRACK_COMPARE_MODE` to `shadow`.
3. After the shadow stage: whether comparisons are shown, and that they then publish with no
   human reading each one.
