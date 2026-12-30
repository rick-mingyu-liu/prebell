/**
 * Rick's watchlist seed: Nvidia's real late 10-Q (EDGAR values, 2026-12) with its notice and deadline rows, the
 * other tracked companies' next 10-K deadlines, earnings dates, and the published earnings check for Nvidia's
 * Nov 17 results 8-K. Read on 2026-12-11 (ET).
 */

export const TODAY = "2026-12-11";
/** 12:00 PM ET on 2026-12-11. */
export const NOW = "2026-12-11T17:00:00Z";

const DIR = "https://www.sec.gov/Archives/edgar/data/1045810";
const idx = (acc: string) => `${DIR}/${acc.replaceAll("-", "")}/${acc}-index.htm`;

const filing = (acc: string, form: string, items: string, filed: string, accepted: string, period: string | null, readState = "none") =>
  `INSERT INTO tracked_filings (accession, ticker, cik, form, items, filing_date, accepted_at, period, index_url, doc_url, read_state, attempts, first_seen_at)
   VALUES ('${acc}','NVDA',1045810,'${form}','${items}','${filed}','${accepted}',${period ? `'${period}'` : "NULL"},'${idx(acc)}',
     ${acc === "0001045810-26-000101" ? `'${DIR}/000104581026000101/nvda-20261025.htm'` : "NULL"},'${readState}',${readState === "read" ? 1 : 0},'${accepted}');`;

export const REASON_FIRST =
  "NVIDIA Corporation, or NVIDIA, is unable to file its Quarterly Report on Form 10-Q for the quarterly period ended October 25, 2026, by the prescribed due date without unreasonable effort or expense because of the circumstances described below.";
/** Test filler, not from the filing: markup that must come out as literal text. */
export const REASON_FILLER = "Test filler line, not from the filing: <b>tags</b> **stars** [link](javascript:alert(1))";

/** The Nov 23 8-K's item text as stored: its heading, one sentence of the filing, and a line of markup to stay text. */
export const BODY_FIRST = "Item 5.02. Departure of Directors or Certain Officers; Election of Directors.";
export const BODY_FILLER = "Test filler line, not from the filing: <i>tags</i> [link](javascript:alert(2))";

export const TRACKED_SEED = [
  filing("0001045810-26-000101", "10-Q", "", "2026-12-09", "2026-12-09T21:41:29Z", "2026-10-25"),
  filing("0001045810-26-000100", "8-K", "5.02", "2026-12-09", "2026-12-09T21:39:34Z", "2026-12-07"),
  filing("0001045810-26-000095", "NT 10-Q", "", "2026-12-04", "2026-12-04T21:45:13Z", "2026-12-04", "read"),
  filing("0001045810-26-000090", "8-K", "5.02,9.01", "2026-11-23", "2026-11-23T13:57:54Z", "2026-11-22"),
  filing("0001045810-26-000088", "8-K", "2.02,9.01", "2026-11-17", "2026-11-17T21:20:51Z", "2026-11-17"),
  `INSERT INTO tracked_notices (accession, ticker, late_form, period_end, seeks_extension, change_expected, reason, reason_cut)
   VALUES ('0001045810-26-000095','NVDA','10-Q','2026-10-25',1,1,'${REASON_FIRST}' || char(10) || '${REASON_FILLER}',1);`,
  `INSERT INTO tracked_texts (accession, ticker, body, body_cut)
   VALUES ('0001045810-26-000090','NVDA','${BODY_FIRST}' || char(10) || '${BODY_FILLER}',0);`,
  `INSERT INTO tracked_deadlines (ticker, form, period_end, due_date, rule_days, filer, extended_due, notice_accession, filed_accession, filed_date, updated_at) VALUES
   ('NVDA','10-Q','2026-10-25','2026-12-04',40,'large','2026-12-09','0001045810-26-000095','0001045810-26-000101','2026-12-09','2026-12-09T22:00:00Z'),
   ('NVDA','10-K','2027-01-31','2027-04-01',60,'large',NULL,NULL,NULL,NULL,'2026-12-11T15:00:00Z'),
   ('TSLA','10-K','2026-12-31','2027-03-01',60,'large',NULL,NULL,NULL,NULL,'2026-12-11T15:00:00Z'),
   ('META','10-K','2026-12-31','2027-03-01',60,'large',NULL,NULL,NULL,NULL,'2026-12-11T15:00:00Z'),
   ('SPCX','10-K','2026-12-31','2027-03-31',90,'other',NULL,NULL,NULL,NULL,'2026-12-11T15:00:00Z');`,
].join("\n");

const cal = (ticker: string, date: string, slot: string, status: string) =>
  `INSERT INTO earnings_calendar (ticker, report_date, time_slot, status, source, first_seen_at, checked_at, updated_at)
   VALUES ('${ticker}','${date}','${slot}','${status}','yahoo','2026-11-01','2026-12-01','2026-12-01');`;

export const EARNINGS_SEED = [
  cal("NVDA", "2026-11-17", "amc", "reported"),
  cal("NVDA", "2027-02-24", "amc", "unconfirmed"),
  cal("TSLA", "2027-01-27", "amc", "confirmed"),
  cal("META", "2027-01-27", "amc", "unconfirmed"),
  // Quarantined: never shown.
  cal("META", "2027-01-20", "unknown", "quarantined"),
  // Not a tracked company.
  cal("AAPL", "2027-01-28", "amc", "confirmed"),
  `INSERT INTO runs VALUES ('earnings:nvda:2026-11-17','earnings','2026-11-17','published',1,NULL,'2026-11-17T21:30:00Z','2026-11-17T21:30:00Z');
   INSERT INTO posts (id, run_key, content_type, template_id, trading_date, slug, facts_r2_key, published_at)
     VALUES (7,'earnings:nvda:2026-11-17','earnings','earnings:v1','2026-11-17','earnings-nvda-2026-11-17',NULL,'2026-11-17T21:40:00Z');
   INSERT INTO post_translations (post_id, lang, status, title, summary, body_md, updated_at)
     VALUES (7,'en','published','Nvidia Q3','Sum','# Nvidia Q3','2026-11-17T21:40:00Z'), (7,'zh','pending',NULL,NULL,NULL,'2026-11-17T21:40:00Z');
   INSERT INTO earnings_filings VALUES ('0001045810-26-000088',1045810,'NVDA','8-K','2.02,9.01','2026-11-17','2026-11-17','2026-11-17T21:20:51Z','x.htm','earnings:nvda:2026-11-17','done','2026-11-17T21:21:00Z');`,
].join("\n");

export const SEED = `${EARNINGS_SEED}\n${TRACKED_SEED}`;

/** Real tables (EDGAR values, 2026-12-29) in the contract's JSON, by accession. */
export const FIGURES: Record<string, string> = {
  // NVDA 10-Q, period ended 2026-10-25.
  "0001045810-26-000101":
    '{"v":1,"rows":[{"metric":"revenue","tag":"Revenues","unit":"USD","quarter":{"current":{"start":"2026-07-27","end":"2026-10-25","value":115844000000,"derived":false},"previous":{"start":"2026-04-27","end":"2026-07-26","value":96221000000,"derived":false},"year_ago":{"start":"2025-07-28","end":"2025-10-26","value":57006000000,"derived":false}}},{"metric":"gross_profit","tag":"GrossProfit","unit":"USD","quarter":{"current":{"start":"2026-07-27","end":"2026-10-25","value":86676000000,"derived":false},"previous":{"start":"2026-04-27","end":"2026-07-26","value":72142000000,"derived":false},"year_ago":{"start":"2025-07-28","end":"2025-10-26","value":41849000000,"derived":false}}},{"metric":"operating_income","tag":"OperatingIncomeLoss","unit":"USD","quarter":{"current":{"start":"2026-07-27","end":"2026-10-25","value":77520000000,"derived":false},"previous":{"start":"2026-04-27","end":"2026-07-26","value":63734000000,"derived":false},"year_ago":{"start":"2025-07-28","end":"2025-10-26","value":36010000000,"derived":false}}},{"metric":"net_income","tag":"NetIncomeLoss","unit":"USD","quarter":{"current":{"start":"2026-07-27","end":"2026-10-25","value":65287000000,"derived":false},"previous":{"start":"2026-04-27","end":"2026-07-26","value":59688000000,"derived":false},"year_ago":{"start":"2025-07-28","end":"2025-10-26","value":31910000000,"derived":false}}},{"metric":"eps_diluted","tag":"EarningsPerShareDiluted","unit":"USD/shares","quarter":{"current":{"start":"2026-07-27","end":"2026-10-25","value":2.7,"derived":false},"previous":{"start":"2026-04-27","end":"2026-07-26","value":2.46,"derived":false},"year_ago":{"start":"2025-07-28","end":"2025-10-26","value":1.3,"derived":false}}}]}',
  // NVDA 10-Q, period ended 2026-04-26.
  "0001045810-26-000052":
    '{"v":1,"rows":[{"metric":"revenue","tag":"Revenues","unit":"USD","quarter":{"current":{"start":"2026-01-26","end":"2026-04-26","value":81615000000,"derived":false},"previous":{"start":"2025-10-27","end":"2026-01-25","value":68127000000,"derived":true},"year_ago":{"start":"2025-01-27","end":"2025-04-27","value":44062000000,"derived":false}}},{"metric":"gross_profit","tag":"GrossProfit","unit":"USD","quarter":{"current":{"start":"2026-01-26","end":"2026-04-26","value":61157000000,"derived":false},"previous":{"start":"2025-10-27","end":"2026-01-25","value":51093000000,"derived":true},"year_ago":{"start":"2025-01-27","end":"2025-04-27","value":26668000000,"derived":false}}},{"metric":"operating_income","tag":"OperatingIncomeLoss","unit":"USD","quarter":{"current":{"start":"2026-01-26","end":"2026-04-26","value":53536000000,"derived":false},"previous":{"start":"2025-10-27","end":"2026-01-25","value":44299000000,"derived":true},"year_ago":{"start":"2025-01-27","end":"2025-04-27","value":21638000000,"derived":false}}},{"metric":"net_income","tag":"NetIncomeLoss","unit":"USD","quarter":{"current":{"start":"2026-01-26","end":"2026-04-26","value":58321000000,"derived":false},"previous":{"start":"2025-10-27","end":"2026-01-25","value":42960000000,"derived":true},"year_ago":{"start":"2025-01-27","end":"2025-04-27","value":18775000000,"derived":false}}},{"metric":"eps_diluted","tag":"EarningsPerShareDiluted","unit":"USD/shares","quarter":{"current":{"start":"2026-01-26","end":"2026-04-26","value":2.39,"derived":false},"year_ago":{"start":"2025-01-27","end":"2025-04-27","value":0.76,"derived":false}}}]}',
  // NVDA 10-K, period ended 2026-01-25.
  "0001045810-26-000021":
    '{"v":1,"rows":[{"metric":"revenue","tag":"Revenues","unit":"USD","quarter":{"current":{"start":"2025-10-27","end":"2026-01-25","value":68127000000,"derived":true},"previous":{"start":"2025-07-28","end":"2025-10-26","value":57006000000,"derived":false},"year_ago":{"start":"2024-10-28","end":"2025-01-26","value":39331000000,"derived":true}},"year":{"current":{"start":"2025-01-27","end":"2026-01-25","value":215938000000,"derived":false},"previous":{"start":"2024-01-29","end":"2025-01-26","value":130497000000,"derived":false}}},{"metric":"gross_profit","tag":"GrossProfit","unit":"USD","quarter":{"current":{"start":"2025-10-27","end":"2026-01-25","value":51093000000,"derived":true},"previous":{"start":"2025-07-28","end":"2025-10-26","value":41849000000,"derived":false},"year_ago":{"start":"2024-10-28","end":"2025-01-26","value":28723000000,"derived":true}},"year":{"current":{"start":"2025-01-27","end":"2026-01-25","value":153463000000,"derived":false},"previous":{"start":"2024-01-29","end":"2025-01-26","value":97858000000,"derived":false}}},{"metric":"operating_income","tag":"OperatingIncomeLoss","unit":"USD","quarter":{"current":{"start":"2025-10-27","end":"2026-01-25","value":44299000000,"derived":true},"previous":{"start":"2025-07-28","end":"2025-10-26","value":36010000000,"derived":false},"year_ago":{"start":"2024-10-28","end":"2025-01-26","value":24034000000,"derived":true}},"year":{"current":{"start":"2025-01-27","end":"2026-01-25","value":130387000000,"derived":false},"previous":{"start":"2024-01-29","end":"2025-01-26","value":81453000000,"derived":false}}},{"metric":"net_income","tag":"NetIncomeLoss","unit":"USD","quarter":{"current":{"start":"2025-10-27","end":"2026-01-25","value":42960000000,"derived":true},"previous":{"start":"2025-07-28","end":"2025-10-26","value":31910000000,"derived":false},"year_ago":{"start":"2024-10-28","end":"2025-01-26","value":22091000000,"derived":true}},"year":{"current":{"start":"2025-01-27","end":"2026-01-25","value":120067000000,"derived":false},"previous":{"start":"2024-01-29","end":"2025-01-26","value":72880000000,"derived":false}}},{"metric":"eps_diluted","tag":"EarningsPerShareDiluted","unit":"USD/shares","year":{"current":{"start":"2025-01-27","end":"2026-01-25","value":4.9,"derived":false},"previous":{"start":"2024-01-29","end":"2025-01-26","value":2.94,"derived":false}}}]}',
  // SPCX 10-Q, period ended 2026-09-30.
  "0001628280-26-066880":
    '{"v":1,"rows":[{"metric":"revenue","tag":"RevenueFromContractWithCustomerExcludingAssessedTax","unit":"USD","quarter":{"current":{"start":"2026-07-01","end":"2026-09-30","value":14575000000,"derived":false},"previous":{"start":"2026-04-01","end":"2026-06-30","value":7814000000,"derived":false},"year_ago":{"start":"2025-07-01","end":"2025-09-30","value":5576000000,"derived":false}}},{"metric":"operating_income","tag":"OperatingIncomeLoss","unit":"USD","quarter":{"current":{"start":"2026-07-01","end":"2026-09-30","value":2791000000,"derived":false},"previous":{"start":"2026-04-01","end":"2026-06-30","value":-143000000,"derived":false},"year_ago":{"start":"2025-07-01","end":"2025-09-30","value":-273000000,"derived":false}}},{"metric":"net_income","tag":"NetIncomeLoss","unit":"USD","quarter":{"current":{"start":"2026-07-01","end":"2026-09-30","value":4404000000,"derived":false},"previous":{"start":"2026-04-01","end":"2026-06-30","value":-541000000,"derived":false},"year_ago":{"start":"2025-07-01","end":"2025-09-30","value":-1054000000,"derived":false}}},{"metric":"eps_diluted","tag":"EarningsPerShareDiluted","unit":"USD/shares","quarter":{"current":{"start":"2026-07-01","end":"2026-09-30","value":0.35,"derived":false},"previous":{"start":"2026-04-01","end":"2026-06-30","value":-0.09,"derived":false},"year_ago":{"start":"2025-07-01","end":"2025-09-30","value":-0.36,"derived":false}}}]}',
  // SPCX 10-Q, period ended 2026-06-30.
  "0001628280-26-052535":
    '{"v":1,"rows":[{"metric":"revenue","tag":"RevenueFromContractWithCustomerExcludingAssessedTax","unit":"USD","quarter":{"current":{"start":"2026-04-01","end":"2026-06-30","value":7814000000,"derived":false},"year_ago":{"start":"2025-04-01","end":"2025-06-30","value":4071000000,"derived":false}}},{"metric":"operating_income","tag":"OperatingIncomeLoss","unit":"USD","quarter":{"current":{"start":"2026-04-01","end":"2026-06-30","value":-143000000,"derived":false},"year_ago":{"start":"2025-04-01","end":"2025-06-30","value":-970000000,"derived":false}}},{"metric":"net_income","tag":"NetIncomeLoss","unit":"USD","quarter":{"current":{"start":"2026-04-01","end":"2026-06-30","value":-541000000,"derived":false},"year_ago":{"start":"2025-04-01","end":"2025-06-30","value":-1008000000,"derived":false}}},{"metric":"eps_diluted","tag":"EarningsPerShareDiluted","unit":"USD/shares","quarter":{"current":{"start":"2026-04-01","end":"2026-06-30","value":-0.09,"derived":false},"year_ago":{"start":"2025-04-01","end":"2025-06-30","value":-0.34,"derived":false}}}]}',
};

const report = (acc: string, ticker: string, cik: number, form: string, filed: string, accepted: string, period: string) =>
  `INSERT INTO tracked_filings (accession, ticker, cik, form, items, filing_date, accepted_at, period, index_url, read_state, first_seen_at)
   VALUES ('${acc}','${ticker}',${cik},'${form}','','${filed}','${accepted}','${period}',
     'https://www.sec.gov/Archives/edgar/data/${cik}/${acc.replaceAll("-", "")}/${acc}-index.htm','none','${accepted}');`;

/** A tracked_figures row; only a done one carries a table. */
export const figuresRow = (acc: string, ticker: string, figures: string | null, state = "done") =>
  `INSERT INTO tracked_figures (accession, ticker, state, attempts, figures, updated_at)
   VALUES ('${acc}','${ticker}','${state}',1,${figures === null ? "NULL" : `'${figures}'`},'2026-12-29T15:00:00Z');`;

/** On top of SEED: two older Nvidia reports, two of SpaceX's, and the five tables. */
export const REPORTS_SEED = [
  report("0001045810-26-000052", "NVDA", 1045810, "10-Q", "2026-05-20", "2026-05-20T20:35:52Z", "2026-04-26"),
  report("0001045810-26-000021", "NVDA", 1045810, "10-K", "2026-02-25", "2026-02-25T21:42:19Z", "2026-01-25"),
  report("0001628280-26-066880", "SPCX", 1181412, "10-Q", "2026-10-22", "2026-10-22T20:03:05Z", "2026-09-30"),
  report("0001628280-26-052535", "SPCX", 1181412, "10-Q", "2026-08-04", "2026-08-04T20:05:48Z", "2026-06-30"),
].join("\n");
export const FIGURES_SEED = [
  SEED,
  REPORTS_SEED,
  ...Object.entries(FIGURES).map(([acc, json]) => figuresRow(acc, acc.startsWith("0001045810") ? "NVDA" : "SPCX", json)),
].join("\n");

/** The state before migration 0010: none of the watchlist tables exist. */
export const NO_TRACKED_TABLES = "DROP TABLE tracked_filings; DROP TABLE tracked_notices; DROP TABLE tracked_texts; DROP TABLE tracked_deadlines; DROP TABLE tracked_figures;";
