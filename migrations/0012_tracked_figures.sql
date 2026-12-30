-- 0012_tracked_figures.sql: the watchlist's report figures (contract
-- docs/superpowers/specs/2026-12-11-watchlist-contract.md, section 8). Additive: one new table, nothing existing
-- changes. Written only by the generator's track:figures step; the site reads the rows whose state is 'done'.

-- One row per quarterly or annual report (Form 10-Q or 10-K) of a tracked company that the step has tried.
CREATE TABLE tracked_figures (
  accession TEXT PRIMARY KEY,
  ticker TEXT NOT NULL,
  -- pending: a try began and EDGAR's structured data did not yet carry this report's figures (or the try did
  -- not finish); done: `figures` holds the table; failed: given up after the tries the step allows.
  state TEXT NOT NULL CHECK (state IN ('pending', 'done', 'failed')),
  -- Tries, each counted before its EDGAR requests.
  attempts INTEGER NOT NULL DEFAULT 0,
  -- JSON, only when done: {"v":1,"rows":[{metric, tag, unit, quarter?, year?}]} (the contract has the shape).
  figures TEXT,
  updated_at TEXT NOT NULL,
  CHECK ((state = 'done') = (figures IS NOT NULL))
);
CREATE INDEX idx_tracked_figures_ticker ON tracked_figures(ticker);
