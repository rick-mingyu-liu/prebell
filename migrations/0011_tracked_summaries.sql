-- 0011_tracked_summaries.sql: watchlist summaries, shadow stage (design
-- docs/superpowers/specs/2026-12-12-watchlist-summaries-design.md). Additive: one new table, nothing existing
-- changes. Written only by the generator's track:summary step; the site does not read it.

-- One row per 8-K or late-filing notice the step has tried to summarise.
CREATE TABLE tracked_summaries (
  accession TEXT PRIMARY KEY,
  ticker TEXT NOT NULL,
  -- pending: a try is under way or did not finish (record.stage says what is next); passed: at least one point passed the checks and the judge;
  -- empty: the writer said there is nothing to summarise; refused: points were written and none passed;
  -- failed: given up after 3 writer tries that did not finish, or checks killed 3 times on one reply.
  state TEXT NOT NULL CHECK (state IN ('pending','passed','empty','refused','failed')),
  -- Writer tries, each counted before its call.
  attempts INTEGER NOT NULL DEFAULT 0,
  -- Model calls for this filing, over all tries, written when each is claimed and before it is made, so never
  -- lower than the calls made (a kill between the claim and this write leaves kv one higher).
  calls INTEGER NOT NULL DEFAULT 0,
  -- JSON array of {quote, en, zh}; only when passed.
  points TEXT,
  -- JSON: the stage, the writer's reply, each point's refusals by code, the judge's replies and verdicts,
  -- prompt versions, models, calls, and why earlier tries did not finish.
  record TEXT NOT NULL,
  writer_version TEXT NOT NULL,
  judge_version TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
