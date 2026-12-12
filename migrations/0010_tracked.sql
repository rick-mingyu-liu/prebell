-- 0010_tracked.sql: Rick's watchlist (contract docs/superpowers/specs/2026-12-11-watchlist-contract.md).
-- Additive: new tables only, nothing existing changes. Written only by the generator; the site reads.

-- Every filing of a tracked company (crates/core/data/tracked.tsv) whose form the watchlist keeps.
CREATE TABLE tracked_filings (
  accession TEXT PRIMARY KEY,
  ticker TEXT NOT NULL,
  cik INTEGER NOT NULL,
  form TEXT NOT NULL,
  -- An 8-K's item numbers as EDGAR lists them ("2.02,9.01"); empty for every other form.
  items TEXT NOT NULL,
  -- EDGAR's filing date (an ET day) and the instant it accepted the filing (RFC 3339, UTC).
  filing_date TEXT NOT NULL,
  accepted_at TEXT NOT NULL,
  -- EDGAR's report date: the period end of a 10-Q or 10-K, the event day of an 8-K. NULL when EDGAR gives none.
  period TEXT,
  index_url TEXT NOT NULL,
  doc_url TEXT,
  -- none: nothing to read; pending: a late-filing notice to be read; read; failed (gave up).
  read_state TEXT NOT NULL CHECK (read_state IN ('none', 'pending', 'read', 'failed')),
  attempts INTEGER NOT NULL DEFAULT 0,
  first_seen_at TEXT NOT NULL,
  CHECK (index_url LIKE 'https://%'),
  CHECK (doc_url IS NULL OR doc_url LIKE 'https://%')
);
CREATE INDEX idx_tracked_filings_ticker ON tracked_filings(ticker, accepted_at);
CREATE INDEX idx_tracked_filings_accepted ON tracked_filings(accepted_at);

-- What code read from a late-filing notice (Form 12b-25, filed as NT 10-Q or NT 10-K). Every column but the
-- key and the ticker is NULL when the notice does not state it in a shape the reader knows.
CREATE TABLE tracked_notices (
  accession TEXT PRIMARY KEY,
  ticker TEXT NOT NULL,
  -- The report that is late ('10-Q', '10-K', ...) and the period it covers.
  late_form TEXT,
  period_end TEXT,
  -- Part II's box: 1 when the company says the report will be filed within the extension, 0 when the box is
  -- left empty.
  seeks_extension INTEGER CHECK (seeks_extension IN (0, 1)),
  -- Part IV (3): 1 when it expects a significant change in results from a year earlier, 0 when not.
  change_expected INTEGER CHECK (change_expected IN (0, 1)),
  -- Part III, the company's own words, from its start; `reason_cut` is 1 when the text was longer.
  reason TEXT,
  reason_cut INTEGER NOT NULL DEFAULT 0 CHECK (reason_cut IN (0, 1))
);
CREATE INDEX idx_tracked_notices_ticker ON tracked_notices(ticker);

-- An 8-K's own words: its item sections, from the first "Item N.NN" heading to the signature, without the
-- exhibit list. Plain text, one paragraph a line. Only 8-Ks filed in the 120 days before they were first seen
-- have a row.
CREATE TABLE tracked_texts (
  accession TEXT PRIMARY KEY,
  ticker TEXT NOT NULL,
  body TEXT NOT NULL,
  -- 1 when the item text ran past the cap and was cut at a line end.
  body_cut INTEGER NOT NULL DEFAULT 0 CHECK (body_cut IN (0, 1))
);

-- When each quarterly and annual report is due under the SEC's form instructions, and how it was met. A rule,
-- never a company's own announcement.
CREATE TABLE tracked_deadlines (
  ticker TEXT NOT NULL,
  form TEXT NOT NULL CHECK (form IN ('10-Q', '10-K')),
  period_end TEXT NOT NULL,
  -- `rule_days` after the period end for a `filer` of this size, moved to the next business day.
  due_date TEXT NOT NULL,
  rule_days INTEGER NOT NULL,
  filer TEXT NOT NULL CHECK (filer IN ('large', 'accelerated', 'other')),
  -- Set when a late-filing notice for this report says it will be filed within the extension (5 calendar
  -- days for a 10-Q, 15 for a 10-K, moved to the next business day).
  extended_due TEXT,
  notice_accession TEXT,
  -- The report itself, once filed.
  filed_accession TEXT,
  filed_date TEXT,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (ticker, form, period_end),
  CHECK ((filed_accession IS NULL) = (filed_date IS NULL))
);
CREATE INDEX idx_tracked_deadlines_due ON tracked_deadlines(due_date);
