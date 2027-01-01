-- 0013_tracked_comparisons.sql: watchlist report comparison, shadow stage (design
-- docs/superpowers/specs/2026-12-29-watchlist-comparison-design.md). Additive: three new tables, nothing
-- existing changes. Written only by the generator's track:text and track:compare steps; the site does not
-- read them.

-- One row per 10-Q or 10-K whose primary document the text step has tried to read.
CREATE TABLE tracked_report_reads (
  accession TEXT PRIMARY KEY,
  ticker TEXT NOT NULL,
  -- pending: a try is under way or did not finish; read: its sections are stored; failed: given up after 3
  -- tries, or the document did not have the sections the rule knows.
  state TEXT NOT NULL CHECK (state IN ('pending', 'read', 'failed')),
  -- Tries under rule_version, each counted before its request.
  attempts INTEGER NOT NULL DEFAULT 0,
  -- The version of the reading rules (sections, prose) this row was tried under; a row under another
  -- version counts as not tried, so a corrected rule reads the document again.
  rule_version TEXT NOT NULL,
  -- Section keys not found in the document, comma separated ('' when all seven were found).
  missing TEXT NOT NULL DEFAULT '',
  -- 1 when the document ran past the read cap and was cut there.
  cut INTEGER NOT NULL DEFAULT 0 CHECK (cut IN (0, 1)),
  -- Characters of prose stored, over all sections.
  chars INTEGER NOT NULL DEFAULT 0,
  updated_at TEXT NOT NULL
);

-- The prose paragraphs of one section of one report, one paragraph a line.
CREATE TABLE tracked_report_texts (
  accession TEXT NOT NULL,
  section TEXT NOT NULL CHECK (section IN ('mda', 'risks', 'legal', 'controls', 'market', 'other', 'notes')),
  ticker TEXT NOT NULL,
  body TEXT NOT NULL,
  PRIMARY KEY (accession, section)
);

-- One row per new report the comparison step has taken up.
CREATE TABLE tracked_comparisons (
  -- The new report.
  accession TEXT PRIMARY KEY,
  ticker TEXT NOT NULL,
  -- The report it is compared with; NULL while unknown and when there is none.
  previous TEXT,
  -- pending: a stage is under way or waits (record.stage says which); passed: at least one point passed the
  -- checks and the judge; empty: nothing changed, or the writer found no change worth a point; refused:
  -- points were written and none passed; failed: given up after the tries; no_previous: the company has no
  -- earlier report to compare with; unreadable: a report's text could not be read.
  state TEXT NOT NULL CHECK (state IN ('pending', 'passed', 'empty', 'refused', 'failed', 'no_previous', 'unreadable')),
  -- Writer tries, each counted before its call.
  attempts INTEGER NOT NULL DEFAULT 0,
  -- Model calls for this comparison, written when each is claimed and before it is made.
  calls INTEGER NOT NULL DEFAULT 0,
  -- JSON: the changed passages handed to the writer (design section 4); set by the brief stage and kept.
  brief TEXT,
  -- JSON array of {unit, kind, section, shape, quote?, was?, en, zh} (shape: now or was); only when passed.
  points TEXT,
  -- JSON: the stage, the brief's counts, the writer's reply, each point's refusals by code, the judge's
  -- replies and verdicts, prompt versions, models, calls, and why earlier tries did not finish.
  record TEXT NOT NULL,
  writer_version TEXT NOT NULL,
  judge_version TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  CHECK ((state = 'passed') = (points IS NOT NULL))
);
CREATE INDEX idx_tracked_comparisons_ticker ON tracked_comparisons(ticker);
