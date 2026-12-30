import Database from "better-sqlite3";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { listHomeIpos, listIpoSlugs, listIposBetween, listIpoWatch, loadIpo } from "../src/lib/ipo";
import { prepareCall, type ToolContext } from "../src/lib/mcptools";
import { getLatestPost, listPosts, type D1Like } from "../src/lib/posts";
import { migrations } from "./d1";
import { bucket, FRIDAY, objects, seed } from "./mcpseed";
import { loadWatchlist } from "../src/lib/tracked";
import { SEED as TRACKED, TODAY } from "./trackedseed";

/**
 * Guards against queries whose cost grows with the archive: the newest brief must be found by walking
 * idx_posts_trading_date backwards, never by reading every translation in a language.
 */
const dir = fileURLToPath(new URL("../../../migrations/", import.meta.url));

function database(analyze: boolean, seedSql = seed()) {
  const sqlite = new Database(":memory:");
  for (const f of migrations) sqlite.exec(readFileSync(dir + f, "utf8"));
  sqlite.exec(seedSql);
  if (analyze) sqlite.exec("ANALYZE");
  return sqlite;
}

/** A D1 stand-in that records each statement's query plan alongside running it. */
function planning(sqlite: Database.Database) {
  const plans: { sql: string; plan: string }[] = [];
  const db: D1Like = {
    prepare(sql: string) {
      let args: unknown[] = [];
      const st = sqlite.prepare(sql);
      const record = () => {
        const rows = sqlite.prepare(`EXPLAIN QUERY PLAN ${sql}`).all(...args) as { detail: string }[];
        plans.push({ sql, plan: rows.map((r) => r.detail).join("\n") });
      };
      const stmt = {
        bind(...values: unknown[]) {
          args = values;
          return stmt;
        },
        async first<T>() {
          record();
          return (st.get(...args) as T | undefined) ?? null;
        },
        async all<T>() {
          record();
          return { results: st.all(...args) as T[] };
        },
      };
      return stmt;
    },
  };
  return { db, plans };
}

const POSTS_SCAN = /SCAN (p|posts)\b|idx_post_translations_lang_status/;

describe.each([false, true])("query plans (ANALYZE: %s)", (analyze) => {
  it("latest_brief walks the trading-date index", async () => {
    for (const args of [{}, { kind: "recap" }, { lang: "zh", full_text: true }]) {
      const { db, plans } = planning(database(analyze));
      const ctx: ToolContext = { db, bucket: bucket(objects()), origin: new URL("https://prebell.site"), now: FRIDAY };
      await prepareCall("latest_brief", args, ctx).run();
      const brief = plans.find((p) => p.sql.includes("FROM posts p"))!;
      expect(brief.plan).toMatch(/SEARCH p USING INDEX idx_posts_trading_date/);
      expect(brief.plan).not.toMatch(POSTS_SCAN);
    }
  });

  it("the archive (three types by default: premarket, recap, week) walks the trading-date index without sorting", async () => {
    for (const lang of ["en", "zh"] as const) {
      for (const type of [null, "week", "earnings"] as const) {
        const { db, plans } = planning(database(analyze));
        await listPosts(db, lang, 2, type);
        // Newest first by the date index, each translation by its key; only a date's ties are sorted.
        expect(plans[0].plan).toMatch(/SCAN p USING INDEX idx_posts_trading_date/);
        expect(plans[0].plan).toMatch(/SEARCH t USING INDEX sqlite_autoindex_post_translations_1 \(post_id=\? AND lang=\?\)/);
        expect(plans[0].plan).not.toMatch(/SCAN t\b|idx_post_translations_lang_status|TEMP B-TREE FOR ORDER BY/);
      }
    }
  });

  it("getLatestPost (the home page) walks the trading-date index", async () => {
    for (const lang of ["en", "zh"] as const) {
      for (const type of ["premarket", "recap", "earnings"] as const) {
        const { db, plans } = planning(database(analyze));
        await getLatestPost(db, lang, type);
        expect(plans[0].plan).toMatch(/SEARCH p USING INDEX idx_posts_trading_date/);
        expect(plans[0].plan).not.toMatch(POSTS_SCAN);
      }
    }
  });
});

/**
 * The IPO reads stay on the keys and indexes of migration 0009. The watch list alone reads ipo_watch whole: the
 * table is the hand-kept list of tracked IPOs (a handful a year), and the read is capped at 20 rows.
 */
const IPO_SEED = readFileSync(new URL("../../../db/seed-ipo-preview.sql", import.meta.url), "utf8");

describe.each([false, true])("IPO query plans (ANALYZE: %s)", (analyze) => {
  it("the calendar's IPOs walk the first-trade-date index", async () => {
    const { db, plans } = planning(database(analyze, IPO_SEED));
    await listIposBetween(db, "2026-11-16", "2026-11-20", "en");
    expect(plans).toHaveLength(1);
    expect(plans[0].plan).toMatch(/SEARCH ipo_watch USING INDEX idx_ipo_watch_date \(first_trade_date>\? AND first_trade_date<\?\)/);
  });

  it("the watch list is one capped read of the hand-kept list", async () => {
    const { db, plans } = planning(database(analyze, IPO_SEED));
    await listIpoWatch(db, "2026-11-11", "en");
    expect(plans).toHaveLength(1);
    expect(plans[0].sql).toMatch(/LIMIT 20$/);
  });

  it("an IPO page reads each table by its key or index, never a whole table", async () => {
    const { db, plans } = planning(database(analyze, IPO_SEED));
    await loadIpo(db, "anthropic", "en");
    expect(plans).toHaveLength(6);
    const plan = (table: string) => plans.find((p) => new RegExp(`FROM ${table}\\b`).test(p.sql))!.plan;
    expect(plans[0].plan).toMatch(/SEARCH ipo_watch USING INDEX sqlite_autoindex_ipo_watch_1 \(slug=\?\)/);
    expect(plan("ipo_facts")).toMatch(/SEARCH f USING INDEX sqlite_autoindex_ipo_facts_1 \(accession=\?\)/);
    expect(plan("ipo_facts")).toMatch(/SEARCH g USING INDEX sqlite_autoindex_ipo_filings_1 \(accession=\?\)/);
    expect(plan("ipo_filings")).toMatch(/SEARCH ipo_filings USING INDEX idx_ipo_filings_slug \(slug=\?\)/);
    expect(plan("ipo_items")).toMatch(/SEARCH ipo_items USING INDEX idx_ipo_items_slug \(slug=\? AND kind=\?\)/);
    expect(plan("ipo_trading")).toMatch(/SEARCH ipo_trading USING (COVERING )?INDEX sqlite_autoindex_ipo_trading_1 \(slug=\?/);
    // The write-ups: a range on posts' unique run_key, then each one's translation by its primary key.
    expect(plan("posts")).toMatch(/SEARCH p USING INDEX sqlite_autoindex_posts_\d \(run_key>\? AND run_key<\?\)/);
    for (const p of plans) expect(p.plan, p.sql).not.toMatch(/SCAN (ipo_\w+|f|g|p|t|posts|post_translations)\b/);
  });

  it("the home page's IPO section is one read: the hand-kept watch list, every detail by key or index", async () => {
    const { db, plans } = planning(database(analyze, IPO_SEED));
    await listHomeIpos(db, "en", "2026-11-11");
    expect(plans).toHaveLength(1);
    const plan = plans[0].plan;
    expect(plan).toMatch(/SEARCH ipo_trading USING COVERING INDEX sqlite_autoindex_ipo_trading_1 \(slug=\?\)/);
    expect(plan).toMatch(/SEARCH g USING INDEX sqlite_autoindex_ipo_filings_1 \(accession=\?\)/);
    expect(plan).toMatch(/SEARCH ipo_facts USING INDEX sqlite_autoindex_ipo_facts_1 \(accession=\? AND kind=\?\)/);
    expect(plan).toMatch(/SEARCH ipo_items USING INDEX idx_ipo_items_slug \(slug=\? AND kind=\?\)/);
    expect(plan).toMatch(/SEARCH p USING INDEX sqlite_autoindex_posts_\d \(run_key>\? AND run_key<\?\)/);
    // Only the watch list itself is read whole: the hand-kept list of tracked IPOs, capped at 20 rows.
    expect(plan.match(/SCAN \w+/g) ?? []).toEqual(["SCAN ipo_watch"]);
  });

  it("the sitemap's IPO read is capped", async () => {
    const { db, plans } = planning(database(analyze, IPO_SEED));
    await listIpoSlugs(db);
    expect(plans).toHaveLength(1);
    expect(plans[0].sql).toMatch(/LIMIT 200$/);
  });
});

/**
 * Rick's watchlist is four reads, each on a key or an index: the earnings dates by the calendar's key or date index,
 * the latest filings walking the acceptance index backwards (stopping at 40) and the recent notices by a range on it,
 * each filing's notice, 8-K text and earnings check by primary key. Only two tables may be read whole: the deadline rows, a few per
 * tracked company (at most 12), every one of which the page needs; and the figures, one row a 10-Q or 10-K (about 16 a
 * year), all of the tracked companies, so with statistics SQLite may prefer a scan to the ticker index.
 */
const TRACKED_BULK = `${TRACKED}
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 600)
INSERT INTO tracked_filings (accession, ticker, cik, form, items, filing_date, accepted_at, period, index_url, read_state, first_seen_at)
SELECT printf('0009999999-25-%06d', i), CASE i % 4 WHEN 0 THEN 'NVDA' WHEN 1 THEN 'TSLA' WHEN 2 THEN 'META' ELSE 'SPCX' END, 1,
  CASE WHEN i % 50 = 0 THEN 'NT 10-Q' ELSE '8-K' END, '8.01', date('2025-01-01', '+' || (i / 2) || ' days'),
  strftime('%Y-%m-%dT%H:%M:%SZ', '2025-01-01', '+' || (i * 12) || ' hours'), NULL, 'https://www.sec.gov/x', 'none', '2025-01-01T00:00:00Z'
FROM n;
WITH RECURSIVE n(i) AS (SELECT 50 UNION ALL SELECT i + 50 FROM n WHERE i < 600)
INSERT INTO tracked_notices (accession, ticker, late_form, period_end, seeks_extension, change_expected, reason, reason_cut)
SELECT printf('0009999999-25-%06d', i), 'NVDA', '10-Q', NULL, 1, 0, 'x', 0 FROM n;
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 600)
INSERT INTO tracked_texts (accession, ticker, body, body_cut)
SELECT printf('0009999999-25-%06d', i), 'NVDA', 'Item 8.01 Other Events.', 0 FROM n WHERE i % 50 <> 0;
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 80)
INSERT INTO tracked_figures (accession, ticker, state, attempts, figures, updated_at)
SELECT printf('0009999999-25-%06d', i), CASE i % 4 WHEN 0 THEN 'NVDA' WHEN 1 THEN 'TSLA' WHEN 2 THEN 'META' ELSE 'SPCX' END,
  'done', 1, '{"v":1,"rows":[]}', '2025-01-01T00:00:00Z' FROM n;`;

describe.each([false, true])("watchlist query plans (ANALYZE: %s)", (analyze) => {
  it("reads each table by its key or index; only the tracked companies' deadline and figures rows whole", async () => {
    const { db, plans } = planning(database(analyze, TRACKED_BULK));
    await loadWatchlist(db, "en", TODAY);
    expect(plans).toHaveLength(4);
    const plan = (table: string) => plans.find((p) => new RegExp(`FROM ${table}\\b`).test(p.sql))!.plan;
    expect(plan("earnings_calendar")).toMatch(/SEARCH earnings_calendar USING INDEX/);
    const filings = plans.find((p) => p.sql.includes("FROM tracked_filings"))!.plan;
    expect(filings).toMatch(/SCAN tracked_filings USING INDEX idx_tracked_filings_accepted/);
    expect(filings).toMatch(/SEARCH tracked_filings USING INDEX idx_tracked_filings_accepted \(accepted_at>\?\)/);
    expect(filings).toMatch(/SEARCH f USING INDEX sqlite_autoindex_tracked_filings_1 \(accession=\?\)/);
    expect(filings).toMatch(/SEARCH n USING INDEX sqlite_autoindex_tracked_notices_1 \(accession=\?\)/);
    expect(filings).toMatch(/SEARCH x USING INDEX sqlite_autoindex_tracked_texts_1 \(accession=\?\)/);
    // The earnings check: earnings_filings by its key (SQLite names the index only without statistics).
    expect(filings).toMatch(/SEARCH ef\b/);
    expect(filings).not.toMatch(/SCAN (tracked_filings|f|n|x|ef|p|en|t)\b(?! USING INDEX idx_tracked_filings_accepted)/);
    expect(plan("tracked_figures")).toMatch(
      analyze ? /^(SEARCH|SCAN) tracked_figures\b/ : /SEARCH tracked_figures USING INDEX idx_tracked_figures_ticker \(ticker=\?\)/,
    );
    for (const p of plans) expect(p.plan, p.sql).not.toMatch(/SCAN (earnings_calendar|tracked_notices|tracked_texts|posts|post_translations)\b/);
  });
});
