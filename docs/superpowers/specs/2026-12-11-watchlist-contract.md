# Rick's watchlist: design and data contract

Date: 2026-12-11. Owner's request, 2026-12-11: "we should also have a page for the selected stocks
tracking. but for now, we can just build one for me ... the info we want are from nvda, tsla, spcx,
meta. i think currently, our web is way too general. and also, it did not keep track of a lot of
info like the 10q of [nvda] and the delay of that message ... we also want the calender for those.
and the analysis of those docs."

What he saw: Nvidia filed a late-filing notice (NT 10-Q) on 2026-12-04 and the 10-Q itself on
2026-12-09, and PreBell showed neither, because the generator reads only 8-K Item 2.02 results
releases.

Rick's choices the same day: the page is "Rick's watchlist" at `/en/watchlist` and `/zh/watchlist`
("Rick's picks" can read as recommendations), and it ships "Unlisted first": no masthead link, not
in the sitemap, `noindex`.

## 1. What ships, in two parts

1. **Tracking, page and calendar (this contract).** Written by code, no model. Every filing that
   matters from the tracked companies, the late-filing notice read by code, the SEC deadline for
   each quarterly and annual report, and one page that shows them with the earnings dates PreBell
   already keeps.
2. **Analysis of the filings: not built.** What a model would add (a summary, a Chinese rendering,
   a read of a 10-Q's sections) spends API credit and has more than one possible shape, so its
   shape and spend are Rick's call before anything is written. Part 1 shows the filings' own words
   (a late notice's reason, an 8-K's item text) and nothing of PreBell's own about them.

## 2. The list

`crates/core/data/tracked.tsv`, one row per company, at most 12:

| column | meaning |
| --- | --- |
| `ticker` | the page's symbol; must be on the earnings watchlist (`watchlist.tsv`) |
| `cik` | SEC CIK |
| `filer` | `large`, `accelerated` or `other`: the box the company checks on the cover of its latest 10-Q or 10-K. It sets the deadline rule only when EDGAR's submissions JSON gives no size class: the check reads EDGAR's `category` ("Large accelerated filer", "Accelerated filer", "Non-accelerated filer") at every run and that wins |
| `fiscal` | `month-end:<MM>` (fiscal year ends on the last day of month MM, quarters on calendar month ends) or `last-sunday:<MM>` (a 52/53-week year ending on the last Sunday of month MM, quarters 13 weeks apart) |
| `notes` | where the two columns above were read |

At launch: NVDA (large, last-sunday:01), TSLA, META (large, month-end:12), SPCX (other, month-end:12).

## 3. The check (`track:check`)

No new cron. An earnings poll queues one `track:check` message (on `prebell-earnings`, so EDGAR is
never read by two jobs at once) when `TRACK_ENABLED` is exactly `"true"`, the poll is inside the
earnings window, and the company checked longest ago was checked 15 or more minutes ago. One
message checks **one** company, the stalest: one EDGAR request for its submissions JSON
(`data.sec.gov/submissions/CIK##########.json`), at most one more for a document to read: a
late-filing notice before an 8-K, the newest first. With four companies each is checked about
every 20 minutes.

- **Forms kept** (anything else, such as Forms 3/4/144 and prospectus supplements, is not stored):
  `10-K`, `10-K/A`, `10-KT`, `10-Q`, `10-Q/A`, `10-QT`, `NT 10-K`, `NT 10-Q`, `8-K`, `8-K/A`,
  `DEF 14A`, `DEFM14A`, `DEF 14C`, `PRE 14A`, `PRE 14C`, `S-1`, `S-3`, `S-3ASR`, `S-4`.
- **How far back**: filings whose filing date is within the last 400 days.
- **Late-filing notice**: an `NT 10-K` or `NT 10-Q` is stored `pending` and its document (Form
  12b-25) is read by code, at most 3 tries: which report is late, the period it covers, whether the
  Part II box is checked (the company says it will file within the extension), Part IV (3) (whether
  it expects a significant change in results), and Part III, the company's stated reason, kept
  word for word from its start to at most 6,000 characters (cut at a paragraph end, or within one
  paragraph longer than that at a sentence or word end). The form's own instruction is left out.
  So is a forward-looking statements notice, from its heading to the end of Part III; that does
  not count as a cut.
  The late report itself is the form code's (`NT 10-Q` is a late 10-Q). Boxes are read as ☒ ☑
  `[X]` (checked) and ☐ □ `[ ]` (empty), and as þ ý / ¨, the boxes of a document set in Wingdings;
  any other drawing of a box reads as unknown, never guessed. At most the first 128 KB of the
  document is read.
- **An 8-K's own text**: an `8-K` or `8-K/A` filed in the 120 days before it is first seen, whose
  EDGAR item list names an item other than 9.01, is stored `pending` and its primary document is
  read by code, at most 3 tries: its item sections from the first "Item N.NN" heading to the
  signature, without Item 9.01 (the exhibit list), word for word, to at most 6,000 characters (cut
  the same way as a notice's reason). A forward-looking statements notice is left out from its
  heading to the next item heading. Where it closes the items (the signature or the exhibit list
  follows) that does not count as a cut; where another item follows, what was left out cannot be
  told from the notice and the text is marked as cut. Exhibits are not read. An older 8-K, or one
  with only its exhibit list, is listed without its text.
- **Deadlines**: for each tracked company, one row per 10-Q or 10-K it filed for a period that
  ended in the last 400 days, and one row per report not yet filed: each period the `fiscal` rule
  gives that ended in the last 400 days or ends in the next 100, is after the period of the
  company's first stored report, and has no report on file. So a report still missing when a later
  one is filed keeps its row (overdue), and a new registrant gets none for quarters before its
  first report. A company with no report stored has no rows. A period is also not missing when an
  amendment or a transition report (`10-Q/A`, `10-KT`) with that period is on file, or when an
  original 10-Q or 10-K that EDGAR gives no period for was filed after it (it stands for the
  latest period of its kind before the filing that has no report): those get no row of their own,
  and none is shown as overdue for them. An amendment with no period covers nothing.
  - Period ends of reports not yet filed come from the `fiscal` rule. If a filed report's period is
    one the rule does not give, the rule is wrong for that company: the check writes no row for a
    report not yet filed (a wrong one could read as overdue) and raises one `track-fiscal:<ticker>`
    warning a day until `tracked.tsv` is fixed.
  - A report already on file keeps the due date, days and size class its row was given; only a row
    for a report not yet filed follows a change of size class.
  - Due date: Form 10-Q General Instruction A.1 (40 days after the quarter for large accelerated and
    accelerated filers, 45 for all others) and Form 10-K General Instruction A.(2) (60 days after
    the year for large accelerated filers, 75 for accelerated filers, 90 for all others); a day
    that is a Saturday, Sunday or federal holiday moves to the next business day.
  - Extended date: only when a notice for that report has its Part II box checked and was filed
    no later than one business day after the due date (Rule 12b-25(a)): the fifth calendar day
    after the due date for a 10-Q, the fifteenth for a 10-K (Form 12b-25, Part II (b)), moved the
    same way. With more than one notice for a report, the newest that gives the extension counts
    and the row names it; if none does, the row names the newest notice.
  - Checked on 2026-12-11 against every 10-Q and 10-K in the four companies' EDGAR histories (70
    reports): each was filed on or before its computed due date except Nvidia's 10-Q for the
    quarter ended 2026-10-25 (due 2026-12-04, notice 2026-12-04, extended to 2026-12-09, filed
    2026-12-09).

## 4. Tables (`migrations/0010_tracked.sql`)

Written only by the generator. Every text column came from EDGAR and is rendered as plain text.

### `tracked_filings`

| column | notes |
| --- | --- |
| `accession` | primary key |
| `ticker`, `cik` | from the list |
| `form` | one of the forms kept |
| `items` | an 8-K's item numbers, comma-separated, as EDGAR lists them (`2.02,9.01`); `''` otherwise |
| `filing_date` | EDGAR's filing date, `YYYY-MM-DD` (an ET day; a filing accepted after 17:30 ET carries the next business day) |
| `accepted_at` | when EDGAR accepted it, RFC 3339 UTC (`2026-12-09T21:41:29Z`). Order and show filings by this |
| `period` | EDGAR's report date: the period end for a 10-Q/10-K, the event day for an 8-K; NULL when none |
| `index_url` | the filing's index page on `https://www.sec.gov/` |
| `doc_url` | the primary document on `https://www.sec.gov/`, or NULL |
| `read_state`, `attempts` | the notice reader's bookkeeping; the site ignores them |
| `first_seen_at` | when the check first stored it (RFC 3339 UTC) |

### `tracked_notices` (one per `NT 10-K` / `NT 10-Q` once read)

| column | notes |
| --- | --- |
| `accession` | the notice's filing |
| `ticker` | |
| `late_form` | the report that is late, from the notice's form code: `10-Q` or `10-K` |
| `period_end` | `YYYY-MM-DD`; NULL when unread |
| `seeks_extension` | 1: the Part II box is checked (the company says the report will be filed within the extension); 0: left empty; NULL: unread |
| `change_expected` | 1 / 0 / NULL: Part IV (3), a significant change in results from a year earlier is expected |
| `reason` | Part III from its start, the company's own words, one paragraph or bullet per line (`\n`); NULL when unread |
| `reason_cut` | 1 when Part III ran past the 6,000-character cap and was cut |

### `tracked_texts` (one per 8-K once read)

| column | notes |
| --- | --- |
| `accession` | the 8-K's filing |
| `ticker` | |
| `body` | the item text, the company's own words, one paragraph per line (`\n`) |
| `body_cut` | 1 when the filing's items have more than `body`: past the 6,000-character cap, or lines were left out between a forward-looking statements heading and a later item |

### `tracked_deadlines` (primary key `ticker, form, period_end`)

| column | notes |
| --- | --- |
| `form` | `10-Q` or `10-K` |
| `period_end` | the quarter or fiscal year end |
| `due_date` | the rule's date |
| `rule_days` | 40, 45, 60, 75 or 90 |
| `filer` | `large`, `accelerated`, `other` |
| `extended_due`, `notice_accession` | set together when a notice with its box checked, filed in time, covers this report; `notice_accession` alone when a notice covers it without giving the extension |
| `filed_accession`, `filed_date` | the report, once it is on file (both or neither) |

States the site derives (today is the ET day):

- **filed**: `filed_date` set. On time when `filed_date <= due_date`; within the extension when
  `due_date < filed_date <= extended_due`; otherwise late.
- **upcoming**: not filed and `today <= due_date`.
- **extended**: not filed, `due_date < today`, and `today <= extended_due`.
- **overdue**: not filed and past `due_date` (and past `extended_due` when there is one).

## 5. The page (`/[locale]/watchlist`)

Unlisted: `robots: { index: false }`, not in the sitemap, no masthead or footer link, no link from
any other page. Both languages. The paper look of the rest of the site (no pills, no boxes).

1. **Head**: "Rick's watchlist" / "Rick 的关注列表" and one line saying what the page is: the
   companies Rick follows, their SEC filings and dates, not recommendations.
2. **Companies**: one entry per tracked company in list order: logo (or ticker tile), name, ticker
   linking to `/t/<ticker>`; the next report date from `earnings_calendar` with its
   confirmed/unconfirmed mark; the next SEC deadline; and one flag line when a report is in the
   extended or overdue state or a late-filing notice arrived in the last 30 days.
3. **Dates ahead**: one list by date, from today for 120 days: earnings report dates
   (`earnings_calendar`, not quarantined) and SEC deadlines of reports not yet filed (the extended
   date when there is one). A deadline is labelled as an SEC deadline, never "confirmed".
4. **Recent filings**: newest first by `accepted_at`, the latest 40. Each row: the ET day and time
   EDGAR accepted it, the ticker, the form's label, and
   - an 8-K's items by name (table below; `9.01` is not shown beside another item; an item not in
     the table shows as "Item 6.01"), a link to PreBell's earnings check when one is published
     for that accession (`earnings_filings.accession` → its run's post), and, when its text is
     stored, "What the filing says" / "文件原文": the item text behind a disclosure, labelled as
     quoted from the filing in the company's own words, with the filing link;
   - a 10-Q or 10-K's period, and from its deadline row "Due Dec 4; filed Dec 9, within the
     extension" (or on time: nothing more than the period; or late: "after the Dec 4 deadline");
   - a late-filing notice's report and period, "says it will file by Dec 9, 2026" when its
     deadline row has an extended date, "expects a significant change in results from a year
     earlier" when `change_expected` is 1, and the stored reason behind a "The company's stated
     reason" disclosure, as plain text, labelled as the filing's own words, with "(continues in
     the filing)" when `reason_cut` is 1;
   - a link to the filing's index page (only `https://www.sec.gov/`).

With the tables missing (before migration 0010) or empty, the page still renders: the companies
with their earnings dates, and "No filings tracked yet."

### Form labels

| form | EN | ZH |
| --- | --- | --- |
| `10-K` | Annual report (10-K) | 年度报告（10-K） |
| `10-K/A` | Amended annual report (10-K/A) | 年度报告修订（10-K/A） |
| `10-KT` | Transition report (10-KT) | 过渡期报告（10-KT） |
| `10-Q` | Quarterly report (10-Q) | 季度报告（10-Q） |
| `10-Q/A` | Amended quarterly report (10-Q/A) | 季度报告修订（10-Q/A） |
| `10-QT` | Transition report (10-QT) | 过渡期报告（10-QT） |
| `NT 10-K` | Late-filing notice for the annual report (NT 10-K) | 年度报告延期提交通知（NT 10-K） |
| `NT 10-Q` | Late-filing notice for the quarterly report (NT 10-Q) | 季度报告延期提交通知（NT 10-Q） |
| `8-K` | Current report (8-K) | 重大事项报告（8-K） |
| `8-K/A` | Amended current report (8-K/A) | 重大事项报告修订（8-K/A） |
| `DEF 14A` | Proxy statement (DEF 14A) | 股东大会委托书（DEF 14A） |
| `DEFM14A` | Merger proxy statement (DEFM14A) | 并购委托书（DEFM14A） |
| `DEF 14C` | Information statement (DEF 14C) | 信息说明书（DEF 14C） |
| `PRE 14A` | Preliminary proxy statement (PRE 14A) | 初步委托书（PRE 14A） |
| `PRE 14C` | Preliminary information statement (PRE 14C) | 初步信息说明书（PRE 14C） |
| `S-1` | Registration statement (S-1) | 注册声明（S-1） |
| `S-3` | Shelf registration statement (S-3) | 储架注册声明（S-3） |
| `S-3ASR` | Automatic shelf registration statement (S-3ASR) | 自动储架注册声明（S-3ASR） |
| `S-4` | Registration statement for a merger or exchange (S-4) | 并购或换股注册声明（S-4） |

### 8-K items (Form 8-K's own headings, shortened)

| item | EN | ZH |
| --- | --- | --- |
| 1.01 | Entered a material agreement | 签订重大协议 |
| 1.02 | Ended a material agreement | 终止重大协议 |
| 1.03 | Bankruptcy or receivership | 破产或接管 |
| 1.05 | Material cybersecurity incident | 重大网络安全事件 |
| 2.01 | Completed an acquisition or sale of assets | 完成资产收购或出售 |
| 2.02 | Results of operations | 经营业绩 |
| 2.03 | Took on a material financial obligation | 新增重大债务 |
| 2.04 | Event that accelerates a financial obligation | 触发债务加速到期的事件 |
| 2.05 | Exit or restructuring costs | 退出或重组费用 |
| 2.06 | Material impairment | 重大减值 |
| 3.01 | Delisting notice or listing-rule failure | 退市通知或未满足上市规则 |
| 3.02 | Unregistered sale of shares | 未注册股票发售 |
| 3.03 | Change to shareholders' rights | 股东权利变更 |
| 4.01 | Change of auditor | 更换审计师 |
| 4.02 | Earlier financial statements should not be relied on | 此前财务报表不应再被依赖 |
| 5.01 | Change in control | 控制权变更 |
| 5.02 | Director or officer change, or executive pay | 董事或高管变动、高管薪酬 |
| 5.03 | Charter or bylaw amendment, or fiscal year change | 章程修订或财年变更 |
| 5.05 | Code of ethics change or waiver | 道德准则修订或豁免 |
| 5.07 | Shareholder vote results | 股东投票结果 |
| 7.01 | Regulation FD disclosure | 公平披露（Regulation FD） |
| 8.01 | Other events | 其他事项 |
| 9.01 | Financial statements and exhibits | 财务报表及附件 |

## 6. Flag, cost, failure

- `TRACK_ENABLED` in `crates/generator/wrangler.toml`: on only when exactly `"true"`. Off means no
  `track:check` is queued and nothing is read; the page keeps showing what is stored.
- Per message: at most 2 EDGAR requests and 5 D1 queries (the state read as one batch, the marks
  read and written, the document's attempt and the final write), plus 2 for each alert raised (at
  most 3 alerts) and one mark read in the poll. No model, no search, no R2.
- Before migration 0010 the check marks the company checked and says so in its log line, with no
  alert. A 403/429 from EDGAR raises the shared `sec-throttled` alert once a day.
- A notice or an 8-K that cannot be fetched after 3 tries is marked `failed` with one
  `track-read-failed:<accession>` alert; its row still shows, from the form code alone. A try is counted before the read, so a
  read that is killed counts; after 3 such tries no further read is made. A 403/429 from EDGAR is
  not counted as a try. A notice that is fetched but whose shape the
  reader does not know is `read` with NULL columns, an 8-K without an item heading is `read` with
  no text row, each with one `track-unread` warning.

## 7. Not in this part

Insider transactions (Forms 3/4/144), the company's own 13F, prospectus supplements, annual
meeting dates, a filings section on the public ticker pages (waits for the page to go public), a
second person's list, and any model analysis (not built; Rick's call).

The analysis has since been decided in two steps: summaries of 8-Ks and late notices
(`2026-12-12-watchlist-summaries-design.md`), and a comparison of each quarterly and annual report
with the one before it (section 8 is its first half).

## 8. Report figures (`track:figures`, added 2026-12-29)

Rick, 2026-12-29, looking at the page: "once we get those information, can we fetch those and
write the analysis report? ... i mean we compare with its previous seasons report". Asked what
PreBell should write for each new 10-Q and 10-K, he chose "Both, numbers first (Recommended)": a
table written by code first, then a model-written comparison of the report's text, built switched
off, with a trial budget confirmed before any model call. This section is the table. The written
comparison has its own design: `2026-12-29-watchlist-comparison-design.md`.

### What it is

For each Form 10-Q and Form 10-K of a tracked company (the original forms only: no amendment, no
transition report), the report's own figures beside the previous quarter's and the same period a
year earlier. Five rows, each only when the company tags it: revenue, gross profit, operating
income, net income, diluted EPS. Written by code from EDGAR's structured data
(`https://data.sec.gov/api/xbrl/companyconcept/CIK##########/us-gaap/<Tag>.json`, one document per
tag, the API the earnings checks already read). No model, no search, and the report's document is
not read.

### Which figure goes where

A fact is one entry of a concept document: `start`, `end`, `val`, `accn` (the filing that states
it), `form`, `filed`. Its length is `end - start` in days: a quarter is 80 to 100, nine months 260
to 285, a year 350 to 380. "This report's fact" has `accn` equal to the report's accession. "The
latest fact" for a period is the one with the latest `filed` that is not after this report's
filing date, so a report's table never changes once written and never uses a later restatement.

| Report | Span | Column | The figure |
|---|---|---|---|
| 10-Q | quarter | current | this report's quarter fact whose `end` is the report's period |
| 10-Q | quarter | previous | the latest quarter fact ending within 6 days of the day before the current quarter's `start`; when there is none (the quarter before a first quarter is a fourth quarter, which no company here tags alone), the derived figure below |
| 10-Q | quarter | year ago | this report's quarter fact ending 350 to 380 days before the current `end` |
| 10-K | year | current | this report's year fact whose `end` is the report's period |
| 10-K | year | previous | this report's year fact ending 350 to 380 days before it |
| 10-K | quarter | current | this report's quarter fact ending at the period when it tags one; else the derived figure |
| 10-K | quarter | previous | the latest quarter fact ending within 6 days of the day before that quarter's `start` |
| 10-K | quarter | year ago | the quarter ending at the previous year's `end`: tagged, else derived the same way |

**The derived figure** (the lead's ruling, 2026-12-29; reversible): a fourth quarter is the year
fact less the latest nine-month fact that has the same `start`, and it runs from the day after
the nine months' `end` to the year's `end`. It is the only figure on the page that PreBell
computes, it is stored with `derived: true`, and the page marks each such cell and says how it was
computed. Never for diluted EPS (per-share figures do not subtract), so that cell stays empty. The
earnings checks keep their own rule (a quarter the company never tagged stays a gap,
`earnings/xbrl.rs`); this ruling is for the watchlist table only, because without it the first
live reports (four 10-Ks due March and April 2027, then four first-quarter 10-Qs) would have no
previous quarter to stand beside. Checked on 2026-12-29 where the answer is known: nine months
less six months against the tagged third quarter, in every past period of the four companies that
has all three facts (revenue, gross profit, operating income, net income). Of 201 checks, 167 are
equal and 34 differ, by at most $1 million: a company rounds each figure by itself, so a derived
figure can sit up to $1 million from the one the company would state. The page's note says so.
When the annual report restates earlier quarters, the difference is larger and cannot be told from
the data; the note says that too.

**Per-share figures across a stock split** (after the review, 2026-12-29). A previous quarter's
figure comes from the earlier report, as filed then, so after a stock split its EPS is on the old
share count beside a current EPS on the new one (Nvidia's 10-Q filed 2024-08-28 would have read
$5.98, then $0.67). So the EPS row keeps its `previous` figure only while the share basis is
unchanged: this report's own comparative for a year earlier (the year-ago quarter in a 10-Q, the
previous year in a 10-K) must be within 10% of the figure first filed for that same period, with
the same sign. Otherwise `previous` is absent for EPS, for as long as the first-filed comparative
is on the old basis (up to a year). With no such comparative to test, the figure is kept.

**Tags.** Revenue: the first of `Revenues`, `RevenueFromContractWithCustomerExcludingAssessedTax`,
`RevenuesNetOfInterestExpense` (the earnings checks' order) that has a fact of this report; every
column of the row then comes from that one tag. Then `GrossProfit`, `OperatingIncomeLoss`,
`NetIncomeLoss`, `EarningsPerShareDiluted` (unit `USD/shares`; the others `USD`). At most 7
requests a report. A row with no current figure in any span is left out; a column with no figure
is absent.

Checked on 2026-12-29 against the four companies' fifteen reports filed since November 2025, and
Nvidia's quarter ended 2026-10-25 against its results press release as published in PreBell's
earnings check (revenue
$115.84 billion, net income $65.29 billion, diluted EPS $2.70; a year earlier $57.0 billion, $31.9
billion, $1.30): the same figures.

### The step

- `track:figures` on `prebell-earnings` (the serial queue the polls and checks share, so EDGAR is
  never read by two of them at once). One message does one report.
- `TRACK_FIGURES_ENABLED` in `crates/generator/wrangler.toml`: on only when exactly `"true"`, and
  only with `TRACK_ENABLED` on. Off means no message is queued, and a message that still arrives
  reads nothing.
- Queued by a `track:check` that ran, when that check stored a new 10-Q or 10-K, or when no
  figures message was queued in the last 60 minutes (kv `track_figures_queued`). A figures message
  that leaves a never-tried report behind clears the mark (except after a 403 or 429 from EDGAR,
  which waits for the hour), so the next check (about 5 minutes later) queues the next: the
  reports already stored when it is switched on are filled one a check, newest first.
- One message: read the reports of the last 400 days with their figures rows (one D1 query); pick
  a never-tried report, newest first, else a `pending` one, newest first; write its row as
  `pending` with the try counted; fetch the concept documents; build the table; store `done` with
  the JSON when it is complete.
- **Complete** means every tag the company uses has a row. A tag is in use when its document has
  a fact from another report of the same form (a 10-Q for a 10-Q, a 10-K for a 10-K) that the
  company filed in the 400 days before this one; for revenue, when any of the three tags is.
  When no fetched document has a fact from such a report (a company's first report of a form, as
  SpaceX's first 10-K), a report of the other form filed in those 400 days counts instead, so the
  first 10-K waits for the tags the 10-Qs use. With no earlier report at all, the table is
  complete with the rows it has. EDGAR may publish a report's facts tag by tag, and a table
  stored with rows missing would stay that way, so an incomplete table is not stored: the row
  stays `pending` and is tried again. On the last try an incomplete table with at least one
  row is stored as `done`, with one alert; when that try's own requests fail, the report is
  `failed` like one with no row.
- **"Not yet" is not "nothing".** The structured data is a separate feed from the filing list, so
  a report can be listed before its facts are. A try that finds no fact of this report leaves the
  row `pending`, and it is tried again by a later message, about once an hour (a message that is
  killed is redelivered once, straight away, and counts as a try). After 24 tries with no row at
  all it is `failed` with one alert. A report EDGAR gives no period for is never tried.
- A 403 or 429 from EDGAR ends the message, is not counted as a try and raises the shared
  `sec-throttled` alert. Any other failed request counts as the try.
- Before migration `0012_tracked_figures.sql` the message logs `track:figures: tables missing
  (apply migration 0012); skipped` and does nothing, with no alert; the check itself is untouched.
- Alerts: `track-figures-failed:<accession>` (warn, once: no table after 24 tries) and
  `track-figures-partial:<accession>` (warn, once: a table stored with rows missing). To retry
  either: `delete from tracked_figures where accession = '<accession>'` and `delete from alerts
  where run_key in ('track-figures-failed:<accession>', 'track-figures-partial:<accession>')`, so
  the report is never-tried again and a second failure alerts again.

### `tracked_figures` (`migrations/0012_tracked_figures.sql`)

| Column | Type | Notes |
|---|---|---|
| `accession` | TEXT PK | the 10-Q or 10-K in `tracked_filings` |
| `ticker` | TEXT | |
| `state` | TEXT | `pending`, `done` or `failed` |
| `attempts` | INTEGER | tries, each counted before its requests |
| `figures` | TEXT or NULL | the JSON below; set exactly when `state` is `done` |
| `updated_at` | TEXT | RFC 3339, UTC |

```json
{
  "v": 1,
  "rows": [
    {
      "metric": "revenue",
      "tag": "Revenues",
      "unit": "USD",
      "quarter": {
        "current": { "start": "2026-07-27", "end": "2026-10-25", "value": 115844000000, "derived": false },
        "previous": { "start": "2026-04-27", "end": "2026-07-26", "value": 96221000000, "derived": false },
        "year_ago": { "start": "2025-07-28", "end": "2025-10-26", "value": 57006000000, "derived": false }
      }
    }
  ]
}
```

`metric` is `revenue`, `gross_profit`, `operating_income`, `net_income` or `eps_diluted`, in that
order. `unit` is `USD` or `USD/shares`. A row has `quarter`, `year` or both (a 10-Q: `quarter`
only; a 10-K: `year`, and `quarter` when a fourth quarter can be told), each present only with its
`current`; `previous` and `year_ago` are absent when unknown (`year` has no `year_ago`). `value`
is the figure in the unit, as tagged (dollars, not thousands), and may be negative.

### On the page

In a 10-Q's or 10-K's entry under "Recent filings", when its row is `done`: a disclosure, "The
numbers" / "财务数据", open for each company's newest report that has a table and closed for
older ones.

- A 10-Q: one table. Columns: the metric; "Quarter ended Oct 25, 2026"; "Previous quarter" with
  its end date; "A year earlier" with its end date. The two comparison cells carry the figure and
  the change from it to the current figure.
- A 10-K: "Fiscal year" (the year; the previous year with the change), then "Fourth quarter" in
  the 10-Q's three columns.
- The change is a percentage to one decimal with its sign, shown only when both figures are above
  zero; otherwise the two figures stand without one (a loss to a profit has no meaningful
  percentage). It takes the site's colours for a rise and a fall, as the movers table does.
- A column no row has a figure for is left out (a company's first 10-Q has no previous quarter),
  and a cell without a figure shows a dash.
- English figures: `$115.84B`, `$787M` (whole millions), `−$1.05B`, EPS `$2.70`. Chinese, in the
  table's cells: `1,158.44 亿`, `7.87 亿`, `−10.54 亿`, `8,740 万`, EPS `2.70`, with one line under
  the table that the amounts are in US dollars; with "美元" in every cell a three-column table
  does not fit a 360 px screen.
- Labels: Revenue / 营收; Gross profit / 毛利; Operating income / 营业利润; Net income / 净利润;
  Diluted EPS / 稀释每股收益.
- Under the table: that the figures are as the company tagged them in its SEC reports (structured
  data) and that the previous quarter comes from earlier reports, with no link of its own, since
  the entry's link to the filing follows; and, when a derived cell is shown, its mark and
  that it is the fiscal year less its first nine months, computed by PreBell, because the annual
  report does not tag this quarter separately (never "the company does not report it": its results
  release does), and that it can differ from the company's own figure by rounding (up to
  $1 million), or by more if the annual report restated earlier quarters.
- The site reads `SELECT accession, figures FROM tracked_figures WHERE state = 'done'` for the
  tracked tickers as a fourth read beside the page's three, through the same missing-table guard:
  before migration 0012 the page renders as it does today. Parsing is lenient, as for the other
  tables: an unknown `v`, a row without its metric or whose unit is not its metric's (EPS in
  `USD/shares`, the rest in `USD`), or a figure without a finite `value` and two dates is dropped,
  and a table with no row left is not shown.

### Not in this step

Margins, cash flow (a 10-Q states it for the year to date only), segment figures, non-GAAP
figures, amendments, a figures section on the public ticker pages, and the written comparison of
the report's text (the second half of Rick's choice: its own design, a measurement of real 10-Q
sections first, and no model call before he sets a trial budget).
