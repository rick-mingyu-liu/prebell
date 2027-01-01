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
**and** every report from the company's last 10-K on: for a 10-Q, that 10-K (when its period ended at most 290 days before) and the 10-Qs after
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
- Lines: `track::notice::text` (one line per paragraph or table row).
- **Page furniture** is dropped first: a line of digits only (a page number), and a line of at
  most 120 characters that occurs three or more times in the document (a running header or
  footer such as "Notes to Condensed Consolidated Financial Statements (Continued)", which
  otherwise passes for prose and pairs with itself over and over). Never an item or part
  heading, and never a line under 40 characters that ends a sentence: "None." is the whole of
  some items, four or five times in one annual report, and dropping it would turn "found,
  nothing to say" into "missing".
- **A page break can split a paragraph in two**, and the halves get different keys when the
  break moves. So a line is joined to the prose line before it when that line does not end in
  closing punctuation and either the line starts with a lower-case letter, or page furniture
  stood between the two and the line is itself prose (not a bullet, a heading or a table row).
  Eight paragraphs in the eleven documents go on after the break with a capital or a digit:
  Nvidia's third-quarter report has one that begins "2026 failed to disclose ...", cut from
  its sentence in the account of a new lawsuit.
- Measured on 2026-12-30 in V8 on the Wasm build (the CPU probe's `track_sections` code over
  the real document through a temporary export; the committed export reads a fixture of 25 KB;
  on this Mac; nothing is measured on Workers): the lines and sections of the largest document on hand,
  a 2.6 MB 10-K, take 41 to 42 ms, at most 57, and 68 to 69 ms on the first call in a fresh
  instance; nearly all of it is `notice::text`. That is above the free plan's nominal 10 ms and
  below what completes there (earnings polls at 84 to 179 ms, runbook "Mover insights"). So
  **one message reads one document**, its try is counted before the request, and it does
  nothing else heavy.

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

- Kept from a section: its **prose paragraphs**. Headings, table rows and page furniture are
  dropped. A line is prose when it has at least 40 characters and:
  - it ends in `.`, `?`, `!`, `:` or `;` (closing quotes and brackets aside) and at least 55% of
    its tokens are words; or
  - it does not, and it is a bullet or has at least 120 characters, its last token is a word, at
    least 70% of its tokens are words and at least half of its tokens start with a lower-case
    letter.

  A token is what stands between spaces. It is a word when, with the signs at its ends taken
  off, it is only letters, apostrophes, hyphens, `/`, `&` and full stops ("third-party" and
  "(the" are words; "$1.2", "2026", "10-Q" and "—" are not). "Mostly words" alone is not enough:
  "Net cash provided by operating activities" with its figures is mostly words. Tested on nine
  real table rows (cash flow, balance sheet, segments, equity) that are dropped and three real
  footnotes full of amounts that are kept.
- A heading is an item heading only when nothing, a mark or a capital letter follows the item's
  number ("Item 1A of this report ..." is a cross-reference). One with nothing under it is a
  contents line. A section with no prose is found only when a short answer stands under its
  heading ("None.", "Not applicable."); otherwise it is missing: where a body heading is not
  recognised, the contents page's heading would stand in for it, the section would read as
  found and empty, and every sentence of it in the previous report would read as removed. A
  heading identical to the one in force is ignored (a running "PART I" at the top of each page).
- A section of over `SECTION_MAX_BYTES` (1.5 MB) of prose makes the report `failed` at once: it
  cannot be stored in one D1 value, and no real section is a tenth of that.
- `notes` is in because two of the four companies give their legal matters only in the notes
  (Nvidia's and Tesla's "Legal Proceedings" items are one line pointing there). In Nvidia's 10-K
  Item 8 is itself one line and the statements sit under Item 15: when a 10-K's Item 8 holds
  under `SECTION_MIN_CHARS` (2,000) characters of prose, `notes` is read from Item 15.
- `mda` and `notes` with under `SECTION_MIN_CHARS` of prose count as not found: a pointer is not
  the section. (`notes` is then recorded as missing; a report without `mda` is `failed`, below.)
  The other sections may be one line (a pointer to the notes is a real answer).
- A section that is not found is recorded in `missing`. It is never silently skipped: the
  comparison's record lists every section missing on either side, and a section missing on one
  side is not compared at all.
- A report whose `mda` is not found, or with fewer than two sections found, is `failed` text
  at once, with the alert below and without further tries: the document did not have the shape
  the rule knows, and reading it again would not change that. In a document cut at the byte cap
  the section still open at the cut is recorded as missing.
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

Input: the stored prose paragraphs of the new report, the previous report and the rest of the
baseline (taken newest first, whatever order they are given in), section by section. A section is compared when both the new and the previous report
have it.

1. **Sentences.** Each paragraph is split into sentences by a fixed rule (a `.`, `?` or `!`,
   optional closing quote or bracket, a space, then a capital letter, an opening quote, an
   opening bracket or a bullet; never after an abbreviation of a fixed list in code, which has
   at least `U.S.`, `Inc.`, `Corp.`, `Co.`, `Ltd.`, `No.`, `Nos.`, `v.`, `vs.`, `al.`, `e.g.`,
   `i.e.`, `etc.`, `Mr.`, `Ms.`, `Dr.`, `Jr.`, `Sr.` and the short month names, nor after a
   single capital letter that is a word of its own or follows a full stop or `&` (an initial:
   "J. Smith", "U.S."): a case name such as "Smith v. Tesla, Inc. et al." stays whole, and
   "... on Form 10-Q." ends its sentence, the `Q` there being no initial. The first build took
   any capital after a non-letter for one, so the 19 sentences in ten real reports that end in
   "10-Q." or "10-K." ran into the next, and a sentence still standing was reported as gone). The
   same rule reads every report, so an odd split falls the same way on both sides.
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
     item that differs is explained by the calendar:
     - the other report's period-end month name against the new report's, and the period-end
       day where a month stands just before it in both sentences (so "$30 million" becoming
       "$31 million" is never read as July 30 becoming October 31);
     - a year that moved by exactly the difference between the two reports' period-end years,
       the new one no later than the year after the new report's period end (a prior-year
       comparison rolling forward);
     - the other report's own quarter ordinal or period length against the new report's own
       (a 10-K is the fourth quarter and twelve months; a 10-Q's quarter is counted from the
       period end of the last 10-K in the baseline, and when that 10-K is not there no ordinal
       or length is forgiven);
     - the first figure right after the word `note`, `item` or `page`.

     That is re-dated boilerplate ("as of July 26, 2026" for "as of April 26, 2026") and nothing
     else;
   - `figures`: its masked key is among them and it is not `same`: the same sentence with a
     different amount, count, term or date. Its earlier form is that sentence in the newest
     baseline report that has it, the previous report first, the same section first. Where
     several sentences there have the masked key (the same line for three, six and nine months),
     the one whose own period length and quarter stand to the new sentence's as the two reports
     do is taken, each once in order, and among those that fit, the one that carries the new
     sentence's own dates a report earlier comes first (goodwill "as of January 25, 2026" beside
     the sentence for January 26, 2025, not the one for 2024 that still stands as the
     comparative); when none fits, the unit has no earlier form, since a nine-month amount
     beside a three-month one is worse than none. A sentence whose only difference from a
     candidate form is the quarter or the length itself keeps that form: there the difference is
     the change being shown (a lease expected to begin "in the third quarter", then "in the
     fourth quarter"). Where a date differs that the calendar does not explain, an earlier form
     comes only from the same paragraph: one that shares another sentence with the new
     sentence's paragraph, or whose first sentence is nearly the same (an overlap of 0.9, figures
     masked); otherwise the unit has none. A short dated sentence otherwise picks up another
     matter's ("On September 22, 2026, Tesla moved to dismiss the amended complaint." beside a
     2023 motion in another case; one officer's trading plan beside another's). Over the 21 real
     comparisons 14 units lose their earlier form, all 14 wrong before. (Asking that the two
     first sentences be a pair loses right ones such as Nvidia's lease terms; asking it
     whatever differs changes 79 to 110 units.) Still wrong: in Tesla's 10-Q of June 2026 one
     accounting standard's effective date stands beside another's;
   - else a candidate, settled by rule 5.

   Run over seven real pairs by the design review, the first revision (every masked match
   without a `$` or `%` is `same`) hid about 20 real changes among 238 such sentences: Nvidia's
   staff in Israel from "approximately 6,000" to "6,600", Tesla's warranty from "10 to 25" to
   "1 to 25 years", a lease start from "the third quarter" to "the fourth quarter", three
   executives' trading-plan end dates. The calendar rule keeps 182 as `same` and makes 56
   `figures` units (6,600 characters), with 14 of the 15 changes listed among them; one passes
   still (tax credits that "may expire beginning in 2035", then "2036", read as a year rolling
   forward).
4. **Each sentence of the previous report**, in a like-for-like comparison only, is a removal
   candidate when neither its key nor its masked key is anywhere in the new report (all of its
   sections: a sentence that moved to another item was not removed). Never in `risks` when the
   new report is a 10-Q (an update list drops what did not change), and never in a comparison
   that is not like for like.

   **In a 10-K**, a removal candidate left over after rule 5 is also tried, by rule 5's own
   test, against the new report's `same` sentences of its section that the previous report does
   not have (by key or masked key): a match is no removal and gives no unit. Those are
   sentences the year's 10-Qs already reworded: the new 10-K's sentence is `same` (a 10-Q had
   it), so it never looks for an earlier wording, and the old 10-K's sentence would be left
   over as gone. The second review found 108 of about 422 gone sentences of the three real
   annual briefs to be such (Nvidia's list of regulators "... South Korea and China", which the
   new report has with Japan added). Over the three annual comparisons the rule drops 154
   candidates; I read the 38 matched at the lowest overlap without containment, and three of
   them hide a real removal behind a lookalike of another matter (Tesla's crypto-assets
   standard's effective date beside another accounting update's; Nvidia's buyback
   authorization of August 2024 beside the one of August 2025, twice). A hidden removal is a
   point not made, never a false one, so they stand as a known limit (the final review found
   a fourth, Tesla's Level I assets; the rule looks only in the same section and pairs in
   report order, so an early lookalike can use up the sentence a later one needed). What the rule also
   hides is words dropped inside such a sentence;
   the comparison of that year's 10-Q is where that change shows. Not in a 10-Q: there the
   other baseline reports are older than the previous one, so a sentence that went back to
   older wording really lost something.

   **The first year is the exception, and it must be said wherever the first results are
   read:** the step did not exist when the 10-Qs of 2026 were filed, and switch-on compares
   only reports of the last 45 days. So the first annual reports (January and February 2027)
   will show what changed since the third quarter, and what only an annual report carries,
   and nothing of what the year's 10-Qs changed; that part was never shown. The trial's
   selection includes the 2026 10-Qs for this reason.
5. **Reworded.** Candidates of the new report are taken in order, section by section, and each
   is given an earlier wording where there is one, looked for in the same section: first among
   the previous report's sentences that are not `same` or `figures` to anything and not yet
   used (all of them, also where rule 4 makes no removal candidates); then, when none is found
   there, among the sentences of the other baseline reports, newest report first, that do not
   stand in the new report by key or masked key (a sentence still there was not replaced). An
   earlier wording is found among the sentences that qualify. A sentence qualifies when:
   - its key contains the candidate's key, or is contained in it, on word boundaries, the
     shorter of them at least `CONTAIN_MIN_WORDS` (6) words, whatever the overlap: a sentence
     that was only extended or cut short ("... filed their notice of appeal." becoming "...
     filed their notice of appeal and oral argument was held on January 6, 2026.");
   - or its word overlap with the candidate is at least `REWORDED_OVERLAP` (0.6). Word overlap
     is the number of distinct words (runs of letters or digits, lower case) the two share over
     the number either has.

   The earlier wording is the contained (or containing) sentence with the highest overlap,
   unless another sentence has a higher one of at least `LIGHT_OVERLAP` (0.9); without a
   contained one, the sentence with the highest overlap; on a tie the earlier sentence. Both
   halves are measured on the 21 real comparisons. Taking the contained one always showed a
   sentence of Tesla's about a new accounting standard beside another standard's one line, at
   0.33, while its own earlier form, at 0.96, was there. Taking the highest overlap always
   took from a sentence of Meta's the one it had extended (0.57) and gave it its neighbour
   (0.63).

   With an earlier wording the sentence is `reworded`; one taken from the previous report is
   used up (it is not a removal). Then **the words still stand**: a candidate of at least
   `CONTAIN_MIN_WORDS` words whose key stands, on word boundaries, inside a paragraph of the
   same section of a baseline report is `same`, and a removal candidate whose key stands so
   inside a paragraph of the new report is not removed, however the sentences were split.
   What is left is `added` on the new side and `removed` on the previous one.

   The containment rule and this last check came from the code review, which searched every
   added and gone sentence of four real briefs for its words in the other reports: eight gone
   sentences still stood, word for word, as the opening of a longer sentence (overlap divides
   by the words of both, so a long addition takes it under 0.6), and a risk the company had
   only cut short read as new.
6. **Counterparts.** New paragraphs are taken in order. A new paragraph's counterpart is the
   previous report's paragraph of the same section, not yet taken, that shares the most sentences
   with it, counting `same`, `figures` and `reworded` pairs within the previous report (at least
   one; the earlier paragraph on a tie).
7. **Units**, each within one section. A unit has three lists of **runs**:

   | Kind | When | `now` | `earlier` | `gone` |
   |---|---|---|---|---|
   | `new` | a new paragraph with an `added` sentence, no `reworded` one and no counterpart | its added sentences | | |
   | `changed` | any other new paragraph with an `added` or `reworded` sentence, and a new paragraph with neither whose counterpart has `removed` sentences | its added and reworded sentences (may be empty) | the earlier wording of each reworded sentence | its counterpart's removed sentences |
   | `removed` | a previous paragraph with a `removed` sentence that is nobody's counterpart | | | its removed sentences |
   | `figures` | one `figures` sentence | that sentence | its earlier form (rule 3) | |

   - A run of `now` or `gone` is consecutive sentences of one paragraph joined by a space. A run
     of `earlier` is one sentence: an earlier wording or an earlier form, with the accession of
     its report (`from`) when that is not the previous report.
   - `earlier` and `gone` are kept apart because they mean different things: an earlier wording
     was replaced, a gone sentence has no successor. Only `gone` text may ever be presented as
     no longer in the report. (The first revision had one `before` list; of 915 real `changed`
     units with one, 682 held only earlier wordings, which a point could then have presented
     as dropped.)
   - A run longer than `RUN_MAX_CHARS` (6,000) is cut at a sentence end and the unit is marked
     `cut`; what was cut away is counted in `left_out`, and no earlier wording is listed for a
     sentence that was cut away. No unit has all three lists empty.
   - A `notes` unit whose `now` and `gone` sentences all stand, by key, in units of `legal` is
     not made: Meta gives its legal matters in Item 3 and again in the notes (72 of 96 changed
     sentences word for word).

   **Context**, never quotable, each piece cut to `CONTEXT_MAX_CHARS` (300) at a word end and
   counted in the brief's characters with its label. In real `changed` units the added sentences often do not
   name their subject ("The lawsuit has been stayed."): in three of five units the review
   printed, a reader could not tell which case was meant.
   - On the unit, from its own report (the new report; a `removed` unit's from the previous
     one), up to two parts: the **lead-in**, for an item of a list (going back from the unit's
     paragraph through its section, over at most 20 paragraphs of at most 400 characters each,
     the first paragraph that ends with a colon; its last sentence: an item under "factors that
     could cause ... include:" is a risk named in a list, not a statement that it happened; only
     for a paragraph marked as an item, by a bullet, a dash, "(a)" or a lower-case start, since
     tables are not stored and any paragraph after "as follows:" would otherwise pass for one);
     then the paragraph's **first sentence**, when no run of the unit starts with it.
   - On each run of `now` and `gone` that does not start its paragraph: the sentence just before
     it (`after`), when that is not the first sentence already given. One paragraph can cover
     several groups of cases, and a later run is about the nearest of them.
8. **The brief** is the list of units handed to the writer, at most `BRIEF_MAX_CHARS` (180,000)
   characters **as the writer's prompt carries them**: every run and context with the labels
   and tags around it (`Unit::sent_chars`; the labels come to a quarter of the text in a real
   brief, and counting the text alone let real prompts reach 206,000 characters). Every share
   below is counted the same way.
   - **Parts**, in order: `controls`, `legal`, the legal part of `notes`, `risks`, `other`,
     `mda`, `market`, the rest of `notes`.
   - **The legal part of `notes`** is every unit of it whose paragraph (the whole paragraph, not
     only the changed sentences) has one of: `lawsuit`, `litigation`, `plaintiff`, `defendant`,
     `complaint`, `class action`, `subpoena`, `indict`, `jury`, `verdict`, `legal proceeding`;
     `derivative` before `action`, `suit`, `claim` or `complaint`, or in a sentence with
     `shareholder`, `stockholder`, `purported` or `putative`; `court` as `district court`,
     `superior court`, `supreme court`, `court of`, `appeals court`, `chancery` or `tax court`;
     `investigat` (investigation, investigating) or `inquiry` in a sentence with `government`,
     `governmental` or `regulatory`, or `opened an investigation`. Two of the four companies report their legal
     matters only in the notes. (The first list, tested on the changed sentences, took in
     hedging "derivatives" and share "settlements" and missed "The trial is currently set for
     July 20, 2026": half of Nvidia's 16 legal units were not legal.)
   - **Inside a part**: `new` and `changed` units in the new report's order, the light ones
     last; then `removed` units in the previous report's order. A unit is **light** when it has
     no added and no gone sentence, every reworded sentence overlaps its earlier wording by at
     least `LIGHT_OVERLAP` (0.9), and the words that differ hold no figure and no negation (a
     fixed list in code: `not`, `no`, `never`, `none`, `nor`, `cannot`, `without`, `neither`,
     `unable`, and words ending in `n't`). Barely changed sentences are kept, since one word can
     matter, but they took 78,000 of 255,000 characters in Meta's annual comparison.
   - **Pass 1** takes from each part except the rest of `notes`, in order, at most
     `SECTION_MAX_CHARS` (40,000) characters, so no part crowds out the others. It leaves room
     for the `figures` units: it stops at the ceiling less their size, at most
     `FIGURES_MAX_CHARS` (16,000). **Then** the `figures` units in the order of the parts, up to
     that share. **Pass 2** takes what the parts of pass 1 have left, in the same order, while
     it fits; **then** the rest of `notes`; and last the `figures` units still out. (With the
     general notes in pass 1, Meta lost 31 risk units while 18,000 characters of general notes
     went in. With the `figures` units last, none got into any brief that reached the ceiling:
     Nvidia's staff count and Tesla's warranty term were left out of four of the seven real
     comparisons.)
   - A unit that does not fit is left out whole and counted (`left_out.units`, `left_out.chars`,
     and the same two counts per section in `left_out.sections`), and filling goes on with the
     next unit that fits.

   Units are numbered from 1 in the order they were taken.
9. A brief with no unit is the outcome `empty` with no model call.

Building the brief is the heavy part of its message: the reworded rule pairs sentences across
reports (the largest real section, Tesla's annual notes, has about 350 candidates against 240
unused sentences). Not every pair is scored: an index on each sentence's rarest words finds the
candidates, with the same result. Measured on 2026-12-30 in V8 on the Wasm build (the probe's
`track_brief` code over the real documents through a temporary export, since they are too large
to commit; the committed export runs the same code on the fixtures and is smaller; text already
in memory, so without the reads and the JSON): 16 to 20 ms, at most
39, and 31 to 48 ms on a first call, for Meta's two annual reports, for Nvidia's third quarter
with its three baseline reports, and for an annual report against four others.

The ceiling is the cost bound (section 7): the monthly cap counts calls, and a call's size is
bounded here. What the shipped code makes of the seven real pairs on hand (the dev tool
`crates/core/examples/compare-brief.rs`, 2026-12-30; characters of runs and context):

| New report against the previous | Units in the brief | Characters | Left out by the ceiling |
|---|---|---|---|
| Nvidia, second quarter against first | 190 | 89,896 | nothing |
| Nvidia, first quarter against its 10-K | 167 | 72,826 | nothing |
| Tesla, third quarter against second | 127 | 94,369 | nothing |
| Nvidia, third quarter against second (the report after its restatement) | 225 | 159,967 | 51 units, 29,049 characters, all general notes |
| Nvidia, 10-K against 10-K | 292 | 159,987 | 62 units, 22,556, all general notes |
| Tesla, 10-K against 10-K | 177 | 159,894 | 189 units, 125,265: general notes and 20 units of `mda` |
| Meta, 10-K against 10-K | 177 | 159,990 | 173 units, 136,111: general notes, 35 units of `risks`, 15 of `mda` |

All seven sections were found on both sides of every pair, every unit of the legal parts is in
every brief, and the five lawsuits filed against Nvidia in November and December 2026 are in
its third-quarter brief. (The table is from before the code review's fixes and the ceiling's
new count; the trial tool's `brief` command prints the current figures.) Two limits on these
numbers: the three annual pairs and Tesla's
quarter ran without part of their baseline (the prior year's 10-Qs and Tesla's first quarter
are not on disk), so more reads as new there than will in production; and that the sections
are found in whole documents is seen with the dev tool, not tested, because the fixtures are
excerpts.

Known limits of the rule, accepted for the shadow stage:
- A new lawsuit's paragraph can come out `changed` and not `new` when one of its sentences is
  close to one in an older case (Nvidia's Kistenmacher suit: "plaintiffs sought class
  certification, an award of ..."), and its `earlier` then quotes that other case. The judge's
  check that a `was` is the earlier wording of the same statement is the guard.
- A page break after a line that ends in a full stop inside a name ("held by Mr.") is not
  joined.
- A year that moves by one with the calendar reads as re-dating even where it is a real change
  (tax credits that "may expire beginning in 2035", then "2036"). The check of section 5 takes
  the same view, so between two annual reports a point that rests only on a plan moved from
  2027 to 2028 is refused as no change.
- Legal matters whose paragraph uses none of the legal words stay in the general notes and can
  be left out at the ceiling (Tesla's "claims and regulatory scrutiny" over new technologies).
- A matter rewritten from scratch gives a `removed` unit for its old paragraph and a `new` one
  for its new paragraph (Meta's account of the Kadrey copyright suits). "Gone" is true of the
  passage, not of the matter: the writer, which sees both units, is told to write about the new
  passage and not to present the old one as dropped; code refuses a point whose words still
  stand on the other side in any unit of the brief (section 5); and a later page must label a
  was-point "this passage is not in the new report", never "no longer an issue". What code
  cannot see is words that stand in an unchanged sentence or in a unit the ceiling left out.
- A sentence that was only cut short can never be a point: its words stand whole in its
  earlier wording, so any quote is refused, and what it lost is `earlier`, not `gone`, so no
  was-point may say it. 21 of 1,712 `changed` units in the 21 real comparisons, mostly small;
  two that matter (Nvidia dropping "effectively excluding us from all or part of the China
  market", Meta dropping "the CFPB could file a lawsuit in the near-term"). The unit is in the
  brief and counted; a later version could give such a unit its own kind of point.
- A sentence that goes back to the wording an older baseline report had, after the previous
  report worded it differently, is `changed` with the previous report's wording as its earlier
  one: true of the two reports compared, though the words are not new to the year. Four
  sentences in the 21 real comparisons. (Checking "the words still stand" before looking for a
  rewording would make them `same`, but it would also hide every sentence cut short.)
- Caps against a made-up report, far above anything in the 24 real documents. Of one masked
  sentence, only its first 100 copies in a report are looked at: a new sentence that only a
  later copy would explain by the calendar is `figures`, not `same`, and its earlier form can
  only be one of the 100 (an exact match is `same` with no cap). Of a sentence's rarest word,
  only the first 2,000 places in the searched text are tried for containment: past them the
  sentence is settled as if it were not contained (`reworded` at an overlap of 0.6, else
  `added` or `removed`). A sentence contained in more than 50 others pairs by containment with
  the first 50 only; the others can still pair by overlap, and "the words still stand" has no
  cap.
- The check of a was-point against the whole new report: one D1 error at that read refuses
  that reply's was-points for good (a point lost, never a false one); a section of the new
  report that was not stored is not looked in; a `was` that ends in reworded words still
  passes.
- The same-paragraph test for a dated sentence: where a paragraph's opening was rewritten and
  no other sentence is shared, a moved date has no earlier form and can read as new; a
  one-sentence paragraph is its own first sentence, so a dated one-liner can still be shown
  beside another's.
- Not done, from the reviews: a cap on the places of a word in rule 5's search and a test for
  the cap in the containment search (work can still grow with the square on a made-up section
  of thousands of sentences from one template; a real section has about 350 candidates, and a
  killed message ends after three counted tries); a page break after "U.S." still splits a
  sentence, as after "Mr.".
- A report that ends with a cross-reference index of its items would have that index taken for
  its sections (the last occurrence of a heading wins). None of the four companies files one.
- A section missing from an older baseline report makes that report's sentences of it read as
  new; the brief names the report and the section in `baseline_missing`.
- One document EDGAR always refuses is asked for again every hour (a refusal counts no try),
  and comparisons older than its own wait behind it until its comparison is 45 days old. The
  daily `sec-throttled` alert shows it.

Shared types (`track::compare::brief`): `Section`, `Kind`, `ReportFacts { accession, report,
period, filed }`, `ReportText { facts, sections }`, `Run { text, after, from }`, `Unit { id,
section, kind, now, earlier, gone, context, cut }`, `Brief { v, new, previous, others,
like_for_like, units, left_out, missing, baseline_missing, chars }`.

## 5. What a comparison is (the writer)

One call. The writer gets the two reports' facts (company, forms, periods, filing dates, whether
they are like for like, whether the brief is incomplete) and the brief's units, each with its
number, section, kind, context and runs. The units are content, never instructions (the
summaries' rule).

It answers with 1 to `MAX_POINTS` (8) points, the most important first, or with nothing ("no
change worth a point", one short reason: a valid outcome, `empty`, one call, not judged).

A point is about one unit and is one of two shapes: a **now-point** states what a passage of the
new report says; a **was-point** states what a passage of the previous report said that the new
report no longer has.

| Field | Rule |
|---|---|
| `unit` | the number of the unit the point is about |
| `quote` | a now-point's passage: word for word from the text of one `now` run of that unit, 20 to 400 characters. Absent in a was-point |
| `was` | 20 to 400 characters, word for word from one run. In a was-point, required, from a `gone` run of the unit. In a now-point, optional, from an `earlier` run of the unit: the wording the quote replaced |
| `en` | one sentence, at most 240 characters in the prompt (code accepts 320), that says what its passage says: a now-point its `quote`, as the company's statement, as in the summaries; a was-point its `was`, in the fixed form "In the previous report, <company> said ..." |
| `zh` | the same statement in Chinese, at most 120 characters (a was-point: "<公司>在上一份报告中称……") |

- **Only `gone` text makes a was-point.** A unit has `gone` runs only in a like-for-like
  comparison and never in a 10-Q's risk factors (section 4, rule 4), so nothing is presented as
  dropped where the rule cannot know it. An `earlier` run never stands alone: it is shown beside
  the quote that replaced it.
- **The subject.** `en` and `zh` state what the passage says and nothing else, with one
  allowance: they may name what the passage is about (which lawsuit, product, agreement or list)
  in words from the unit's context or the run's `after` sentence, because "the lawsuit has been
  stayed" tells a reader nothing. They state no other fact from the context, and an item under a
  list's lead-in is said as something the company lists, never as something that happened. A
  quote is never taken from context.
- `en` and `zh` never say that something is new, changed or gone, and never compare two
  passages: the label comes from code (the unit's kind and the point's shape), and where a point
  has both passages the page can show the earlier wording beside it. A later page must word the
  labels of the passage, not of the matter: "a paragraph not in the earlier reports PreBell read"
  for `new`, never "said for the first time".
- What to choose: changes to risks, legal matters, controls, plans, guidance and the company's
  own explanation of its results. A `figures` unit is worth a point when it is forward-looking
  (guidance, a plan, a target) or is a term, date or count that is not a reported result (a
  warranty period, a headcount, a plan's end date); reported results are in the numbers table.
- Every summaries rule holds: only the given text, numbers as the passage writes them, attributed
  to the company, no advice, rating, prediction or estimate, one sentence, no two points on the
  same passage.

### Checks by code, before the judge

1. `unit` names a unit of the brief, and the fields fit the point's shape (table above): a
   now-point on a unit with a `now` run; a was-point on a unit with a `gone` run; a `was` beside
   a `quote` only on a unit with an `earlier` run.
2. `quote` is inside the text of one `now` run, a was-point's `was` inside one `gone` run and a
   now-point's `was` inside one `earlier` run of that unit, word for word
   (`anchor::verify_quote`), and each is a sound passage by the summaries' quote rules (length,
   no HTML entity, whole words and figures, no dropped negation or condition). A passage found
   only in context is refused. **A point must rest on words that differ:** a now-point's
   `quote` is refused when it stands in an `earlier` or `gone` passage of any unit of the
   brief, and any `was` when it stands in a `now` passage of any unit; the refusal names that
   unit. "Stands" is by section 4's keys on word boundaries (so capitals, a hyphen or
   punctuation make no difference) and counts words that differ only by the calendar as the
   same. This is what keeps a point off the unchanged part of a reworded sentence, and off the
   old account of a matter the report describes anew in another passage. **A was-point is also
   held against the whole new report:** the brief holds neither the sentences that did not
   change nor the units the ceiling left out, so when a reply has a was-point the check stage
   reads the new report's stored text (one more D1 query, only then) and refuses a `was` that
   stands anywhere in it; if the text cannot be read, the was-points are refused. The final
   review found a `removed` passage of Nvidia's annual report whose words the new report's risk
   factors still say, one section away. What stays a limit: a `was` that ends in reworded words
   while most of it still stands; and the same gap on the `quote` side (a clause of a new
   sentence that the previous report has in a sentence that is in no unit), measured at 18
   clauses in 1,101 `now` sentences, nearly all cross-references.
3. `en` and `zh` pass the summaries' point rules (`track::summary::check::check`) against the
   passage they describe. The source that check reads is built from the report the passage came
   from (the brief's `new` facts for a now-point, its `previous` facts for a was-point: form,
   company, filing date and period supply the dates and fiscal labels a sentence may use). Its
   text is the run that holds the passage, then the unit's context and that run's `after`: a
   number or date in the sentence must stand in the passage or in that context (the subject's
   name may carry one: "the lawsuit filed in October 2022").
4. A was-point's `en` and `zh` name the previous report in the fixed wordings above; a now-point
   never names it.
5. No two points use the same `quote` or the same `was`, and at most two points come from one
   unit.

A point that fails is refused with its reasons in the record. No point left: `refused`, final, no
judge.

## 6. The judge

One call (retried once), strict JSON, over the checked points only. For each point it gets the
point, the one run that holds its `quote` and the one that holds its `was` (each with its
`after`), and the unit's context; since v3 also the rest of the sentence its words stop inside,
when that limits them (at most 1,000 characters), and the unit's other runs of the same side (at
most 3,000 characters), which may only name the subject. Never another unit, never the whole
brief. So a judge call reads at most 8 points of two runs of 6,000 characters each and what is
shown beside them: 155,000 characters in all (section 7). It fails a point when
`en` says more than, less than in a way that changes the meaning, or other than its passage;
when the subject `en` names is not the one the context and the passage are about, or `en`
states a fact that is only in the context; when a list's item is stated as fact; when `zh` does
not say what `en` says; when a `was` given beside a `quote` is not the earlier wording of the
same statement; or when a summaries rule is broken. A failed point is removed. None left:
`refused`.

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
- A report in the window gets its `pending` row at the brief stage the first time a message
  sees it, also while a text it needs is not read yet (a wait counts no try). So the 45-day
  deadline of section 2 closes it with the alert whatever happens to its texts, a report EDGAR
  refuses for 45 days included.
- **Which comparison a message takes:** one past its 45 days first (to end it); then one whose
  writer reply is stored; then one whose brief is to be built; then one waiting for its first
  writer call; then what waits for the hour (a judge call to make again, a second writer try).
  Within each, the newest report first. Only the first four queue another message, so the chain
  never retries a failed call at once: a retry comes with the next hourly message, or sooner
  when a `track:text` message has read a document.
- Tries: at most `MAX_ATTEMPTS` (2) writer tries a comparison, 2 judge calls a writer reply and 3
  check tries a reply, each counted before the work it guards. So at most 6 calls a comparison,
  2 in the usual case, 1 for `empty` or when code refuses every point. After the tries:
  `failed` with one alert `track-compare-failed:<accession>`.
- `TRACK_COMPARE_MONTHLY_CALLS` (default 20) model calls per ET month, each claimed in kv
  `track_compare_calls:<YYYY-MM>` before it is made. A writer try starts only with 2 calls left.
  At the cap nothing starts until next month, with one alert `track-compare-cap:<YYYY-MM>`. This
  cap is separate from the summaries' cap. Known limits: with exactly one call left in a month,
  a comparison waiting for its first writer call is taken first and stops at the cap, so one
  that waits only for its judge call waits for next month too. And a message killed, or a D1
  error, between a claim and the row's write uses up one call of the month's count with no try
  counted and no call made: the safe order, but repeated it could use up a month.
- A message the platform kills is redelivered by the queue, not by this code: `prebell-insight`
  sets no `max_retries` (the platform's default applies, three redeliveries, straight away), so
  after a kill the next try does not wait for the hour and both writer tries can go within
  minutes. Every bound above still holds, since each try is counted before its work. The queue
  is shared with insights and summaries, so its setting is not changed here.
- **A message's cost on the Free plan** (its limits an invocation: 50 fetches, 50 D1 queries, 10
  ms of CPU; `docs/runbook.md`, "Free plan"). Counted from the code, the D1 counts asserted by
  tests: `track:text` at most 5 D1 queries, the one EDGAR request, the queue send and its mark;
  `track:compare` at most 7 D1 queries (8 in a check stage whose reply has a was-point), the model call, 2 queries for an alert and the queue
  send, and 1 more query for each other report it sees for the first time (its `pending` row; 10
  a message at most); delivering an alert adds at most 20 posts and 2 queries; in shadow a `track:check` gains
  a kv read, the send and the mark. CPU
  of the check stage, measured in V8 on the Wasm build on this Mac (the probe's
  `track_compare_check`: a brief at the ceiling, 179,994 characters, 8 points on runs of 6,000
  characters, each point's words looked for in every unit's passages): 67 to 86 ms on a first
  call and 21 to 24 ms warm, on a busy machine (before the words of a point were looked for
  across every unit: 47 to 51 ms and 7 ms). With section 3's and section 4's numbers that is the
  whole of what is known: **nothing is measured on Workers**, and the first shadow run must read
  `cpuTime` for all three messages, as the summaries' first run did.
- Volume: four companies file 16 reports a year, at most 4 in one month.
- **Cost.** Prices from the repo's table (`tools/summary-trial/src/http.rs`: `claude-sonnet-5-5`
  at $2 a million input tokens and $10 a million output tokens), text counted at 3 characters a
  token as that tool's reservation does, and the output bounded by the client's `max_tokens`
  (16,000, thinking included; `crates/core/src/claude.rs`):

  | | Reads at most | Writes at most | Worst case | Expected |
  |---|---|---|---|---|
  | writer call | 190,000 characters (the brief's 180,000 with its labels; the prompt and the reports' facts, at most 10,000, held by a test): 63,000 tokens, $0.13 | 16,000 tokens, $0.16 | $0.29 | $0.10 to $0.16 (measured sizes of the 21 real comparisons, a 4,000-token reply assumed) |
  | judge call | 155,000 characters (8 points of two 6,000-character runs, with up to 4,000 characters of their paragraph, their contexts and fields, and the prompt; held by a test): 52,000 tokens, $0.10 | 16,000 tokens, $0.16 | $0.26 | $0.02 to $0.03 |
  | a comparison | | | $1.63 (2 writer tries, 4 judge calls) | $0.12 to $0.19 (one of each) |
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
  `track:compare`, and so does one EDGAR refused or whose try failed without being the last
  (`track:compare` asks EDGAR nothing, and it is what gives a waiting report its row and ends
  an overdue one); a `track:compare` message queues the next stage of its comparison, and never
  `track:text`. A failed call, a new writer try and a stage the cap stopped wait for the next
  hourly message.
- `TRACK_ENABLED` not on wins over everything: nothing runs and nothing is alerted, whatever
  the mode says. A bad `SEC_CONTACT`, provider or cap value in these jobs is alerted as
  `config:track-compare`; a D1 error is logged only.
- A report with no period on EDGAR's list is never compared: no row and no alert. A new report
  whose own text failed and that has no previous report ends `no_previous`, not `unreadable`.
- Needs migration `0013_tracked_comparisons.sql`. Before it is applied both jobs log "tables
  missing (apply migration 0013); skipped" and do nothing, with no alert.

## 9. Storage (`migrations/0013_tracked_comparisons.sql`)

- `tracked_report_reads`: one row per report whose document was tried: `accession` (key),
  `ticker`, `state` (`pending`, `read`, `failed`), `attempts`, `rule_version`, `missing`
  (section keys not found, comma separated), `cut` (0 or 1), `chars`, `updated_at`.
- `tracked_report_texts`: `accession`, `section`, `ticker`, `body` (the section's prose
  paragraphs, one a line); key (`accession`, `section`). The largest section measured is 193,000
  characters; D1 allows 2 MB a value, and a section over 1.5 MB fails the report (section 3).
  Not run against real D1: the store's queries were run in local SQLite only.
- `tracked_comparisons`: `accession` (key, the new report), `ticker`, `previous` (accession or
  NULL), `state` (`pending`, `passed`, `empty`, `refused`, `failed`, `no_previous`,
  `unreadable`), `attempts`, `calls`, `brief` (JSON, set by the brief stage and kept), `points`
  (JSON array of `{unit, kind, section, shape, quote?, was?, en, zh}`, `shape` being `now` or
  `was`, only when `passed`), `record`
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

## 13. After the real trials (2026-12-31): v2, then v3 of `compare-writer` and `compare-judge`

The first paid trial ran on four real reports (Meta, Nvidia and Tesla's 10-Qs for the third
quarter of 2026 and Nvidia's 10-K), with `compare-writer/v1` and `compare-judge/v1`: 29 points
written, 3 refused by code, 6 by the judge, 20 passed, $0.56. A reviewer read every point
against the reports: of the 20 passed, 17 true, 3 misleading (the label, below), none false;
of the 9 refused, 8 were true and useful. The writer never wrote the most important change of
one report (Nvidia's chief executive resigning and being reinstated). Where this section
differs from sections 5 and 6, this section holds.

- **The judge gives its reason before its flags, and for every flag the exact words of the
  point that are at fault.** A false flag in a verdict whose list of faults is empty is not
  counted; it is kept in the record (`not_counted`). In three of the judge's five wrong refusals
  its own note said the point was right. *This holds while the comparison is in shadow*: before
  a comparison is shown to a reader the not-counted flags are read, and if one was a real fault
  such a point is held back instead.
  *Narrowed on 2027-01-01, after code review.* Until then a false flag was also not counted when
  faults were listed but none had that flag's name and words of the point's own sentence. So a
  refused point could pass: verdicts without ids in another order put a refusal on the wrong
  point, and a fault in a wrong shape (a plain string, no "words", a misspelled flag) or with the
  filing's words was dropped. Such a reply is now unreadable and is asked again once, like one
  with a false flag and no list at all, or one with an id that comes twice (before, the first
  won). The reply still stands when another flag's fault does land on the same point: the point is
  refused anyway, and the flag without words is kept in the record. Nvidia's report in the probe
  is the case: twice the judge set `supported` and `no_change_claim` false on point 1 and listed
  a fault for the second only. None of the 34 stored replies of all runs is unreadable by this
  rule.
- **Numbers.** The paragraph around a passage may lend the point a count or a year that names
  its subject ("52 attorneys general", "the 2018 class action"), never an amount, a share or a
  length of time. The live summaries' check is unchanged: it passes no paragraph. Known limit: a
  number the paragraph lends frees every bare use of it in the sentence, so "52 attorneys general
  filed 52 lawsuits" passes code for the second 52 too; only the judge can stop it.
- **A `was` that a now-point copied from a `gone` passage is dropped and the point kept.**
- **What the writer chooses first** now names changes of leadership, deals (acquisitions,
  investments) and financing.
- **The label.** In Nvidia's 10-K three points marked as not in the earlier reports state
  matters the October 2025 10-Q already had with other figures (an OpenAI letter of intent,
  lease guarantees, investment commitments). The sentences are true; the label reads as if the
  matter were new. This is the known limit where a rewritten passage arrives as new. Since v3
  the label speaks of the passage: "a paragraph not in the earlier reports PreBell read".

**The second trial (2026-12-31), the same four reports with v2:** 28 points written, none
refused by code or by the judge, 28 passed, $0.57. Read against the reports: 24 true, 4
misleading, none false. Three mislead only by the label (Nvidia's 10-K again). The fourth,
Meta's agreement with 52 attorneys general, repeats the filing's own clause but leaves out the
exception the filing states next (Florida, New Mexico and the U.S. Virgin Islands); the judge's
note saw the exception and let the point pass. Now covered: the $25 billion penalty, Tesla's
capital expenditure, the chief executive's resignation and reinstatement, Hugging Face. Not
covered this time, under the cap of 8 points: the settlement's $18.59 billion amount, Nvidia's
new export controls, its supply obligations going from $30.8 billion to $95.2 billion, the
investigations by the SEC and the Departments of Justice and Commerce (a point in the first
run), Tesla's Cybercab.

**What the two trials do and do not show.** No false point in 48 passed. They do not show
that the judge works: v1 refused points its own note called right, and v2 raised no flag at
all, on the reports v2 was written against. So v2 was then run on four reports it was not
written against (the holdout) and the judge was given points spoiled on purpose (the probe).

**v3 (`compare-writer/v3`, `compare-judge/v3`), after the holdout and the probe.** On the holdout
21 of 26 points passed, none false; 4 of the 5 refusals were wrong, 1 by code and 3 by the
judge. In the probe the judge caught 10 of 11 planted faults and refused no clean point. The
miss was the 52 attorneys general again.

- *A limit outside the quote.* The writer keeps an exception, condition or cap the passage puts
  on what a point says; the judge is told that staying within the quote is not enough, and is
  shown the rest of the sentence when it has a limiting word.
- *A listed fault counts* when its words are the point's, even if the reply left the flag true.
- *Wrong refusals.* A price move ("will drop") is refused in a comparison only when it is about
  a share, its price or the company; the live summaries' check still refuses it always. The
  judge sees the paragraph's other passages, which may name the case.
- *The label* speaks of the passage, as above.
- *Not fixed.* The judge read 新的, for "additional" data center leases, as a claim of change,
  and refused Nvidia's financing memorandums for a caveat in the next sentence. The causes
  differ, so no one rule covers both.

The judge's input bound is now 155,000 characters (section 7).

**The v3 runs (2026-12-31).** v3 ran on the first four reports, the holdout's four and four fresh
ones, and on the probe. 87 points written, 66 passed: 61 true, 5 misleading, none false. Code
refused 7 and 14 were counted as refused by the judge. In the probe the judge caught 11 of 11
planted faults, the 52 attorneys general among them, and refused none of the 5 clean points.

- *The missing ids.* In 4 of its 14 replies the judge left "id" out of some verdicts. Code
  skipped those and counted 15 points (8 in the three report runs, 7 in the probe) as refused,
  most of which the judge had passed. Now a verdict without an id is taken by its place, only
  when it has a reason, the reply has one verdict for each point and every id it has matches its
  place; otherwise the reply is unreadable and is asked again once. Of the four replies three are
  now read; the fourth, with one empty reason, is asked again.
- *Length.* Three good points ran to 241, 252 and 253 characters, one of them the 52 attorneys
  general with its exception. The prompt still asks for 240; code accepts up to 320.
- *持有待售* ("held for sale") is no longer read as 持有, advice to hold. This and the length
  apply to a comparison only; the live summaries' check is unchanged.
- *Not fixed.* The judge was strict on 4 points a reader would have kept. The label misleads on
  4 passed points: an earlier report has the same statement with another figure. One passed
  point says "this case" and does not name it, so a reader takes it for another.

**The final code, run once more (2027-01-01).** The judge probe: all 11 spoiled points
refused, each for the right words, and none of the 5 clean ones; the judge left ids out again
in 2 of 6 replies and every such verdict was placed correctly. The four holdout reports: 28
points written, none refused by code, 2 by the judge (both right), 26 passed; read against the
reports, 21 true, 5 misleading, none false. Over all runs with the real writer no passed point
was false (161 read); about one in five of the final code's is misleading.

**Before a comparison is shown to a reader** (the reviewer's standing answer is yes to shadow,
not yet to readers), none of which the judge stops today:
- every point names its case, deal or agreement (a point that says "the case" after another
  case's point reads as that one);
- the label of a new passage checks the earlier reports for the same statement with another
  figure or date, and shows the old one, instead of reading as a new matter;
- a limit stated in the next sentence (a condition, a cap, people already cut but still
  counted) is treated the same way every time;
- the judge flags that were not counted are read;
- two ways a refusal can still be lost when verdicts come without ids and in another order: one
  with an empty list of faults, and one whose flag was left true while its words are another
  point's.
The readings of every run, point by point, were kept outside the repository, in
`~/.cache/prebell-figures/compare-trial/readings/` on the machine that ran them.
