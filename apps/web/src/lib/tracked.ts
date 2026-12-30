/**
 * Read-only queries over Rick's watchlist tables (migrations/0010_tracked.sql, 0012_tracked_figures.sql; contract
 * docs/superpowers/specs/2026-12-11-watchlist-contract.md). The generator is the only writer.
 *
 * Every text column came from EDGAR and is rendered as plain text. Parsing is lenient: a malformed optional field
 * reads as absent; only a row without its key fields is dropped. A link is kept only on https://www.sec.gov/.
 * Before migration 0010 is applied the tables are missing: the page then shows the companies with their earnings
 * dates and no filings; before 0012, the filings without their figures. Any other error surfaces.
 */

import { addDays, companyName, isDate } from "./earnings";
import { secUrl } from "./ipo";
import type { D1Like, Lang } from "./posts";

/**
 * The tracked companies in list order: `crates/core/data/tracked.tsv`, kept by hand here because the Worker
 * cannot read the file (tests/tracked.test.ts checks that the two match).
 */
export const TRACKED_TICKERS: readonly string[] = ["NVDA", "TSLA", "META", "SPCX"];

/** The contract's form labels (section 5). */
export const FORM_LABELS: Record<string, { en: string; zh: string }> = {
  "10-K": { en: "Annual report (10-K)", zh: "年度报告（10-K）" },
  "10-K/A": { en: "Amended annual report (10-K/A)", zh: "年度报告修订（10-K/A）" },
  "10-KT": { en: "Transition report (10-KT)", zh: "过渡期报告（10-KT）" },
  "10-Q": { en: "Quarterly report (10-Q)", zh: "季度报告（10-Q）" },
  "10-Q/A": { en: "Amended quarterly report (10-Q/A)", zh: "季度报告修订（10-Q/A）" },
  "10-QT": { en: "Transition report (10-QT)", zh: "过渡期报告（10-QT）" },
  "NT 10-K": { en: "Late-filing notice for the annual report (NT 10-K)", zh: "年度报告延期提交通知（NT 10-K）" },
  "NT 10-Q": { en: "Late-filing notice for the quarterly report (NT 10-Q)", zh: "季度报告延期提交通知（NT 10-Q）" },
  "8-K": { en: "Current report (8-K)", zh: "重大事项报告（8-K）" },
  "8-K/A": { en: "Amended current report (8-K/A)", zh: "重大事项报告修订（8-K/A）" },
  "DEF 14A": { en: "Proxy statement (DEF 14A)", zh: "股东大会委托书（DEF 14A）" },
  DEFM14A: { en: "Merger proxy statement (DEFM14A)", zh: "并购委托书（DEFM14A）" },
  "DEF 14C": { en: "Information statement (DEF 14C)", zh: "信息说明书（DEF 14C）" },
  "PRE 14A": { en: "Preliminary proxy statement (PRE 14A)", zh: "初步委托书（PRE 14A）" },
  "PRE 14C": { en: "Preliminary information statement (PRE 14C)", zh: "初步信息说明书（PRE 14C）" },
  "S-1": { en: "Registration statement (S-1)", zh: "注册声明（S-1）" },
  "S-3": { en: "Shelf registration statement (S-3)", zh: "储架注册声明（S-3）" },
  "S-3ASR": { en: "Automatic shelf registration statement (S-3ASR)", zh: "自动储架注册声明（S-3ASR）" },
  "S-4": { en: "Registration statement for a merger or exchange (S-4)", zh: "并购或换股注册声明（S-4）" },
};

/** The contract's 8-K item labels: Form 8-K's own headings, shortened. */
export const ITEM_LABELS: Record<string, { en: string; zh: string }> = {
  "1.01": { en: "Entered a material agreement", zh: "签订重大协议" },
  "1.02": { en: "Ended a material agreement", zh: "终止重大协议" },
  "1.03": { en: "Bankruptcy or receivership", zh: "破产或接管" },
  "1.05": { en: "Material cybersecurity incident", zh: "重大网络安全事件" },
  "2.01": { en: "Completed an acquisition or sale of assets", zh: "完成资产收购或出售" },
  "2.02": { en: "Results of operations", zh: "经营业绩" },
  "2.03": { en: "Took on a material financial obligation", zh: "新增重大债务" },
  "2.04": { en: "Event that accelerates a financial obligation", zh: "触发债务加速到期的事件" },
  "2.05": { en: "Exit or restructuring costs", zh: "退出或重组费用" },
  "2.06": { en: "Material impairment", zh: "重大减值" },
  "3.01": { en: "Delisting notice or listing-rule failure", zh: "退市通知或未满足上市规则" },
  "3.02": { en: "Unregistered sale of shares", zh: "未注册股票发售" },
  "3.03": { en: "Change to shareholders' rights", zh: "股东权利变更" },
  "4.01": { en: "Change of auditor", zh: "更换审计师" },
  "4.02": { en: "Earlier financial statements should not be relied on", zh: "此前财务报表不应再被依赖" },
  "5.01": { en: "Change in control", zh: "控制权变更" },
  "5.02": { en: "Director or officer change, or executive pay", zh: "董事或高管变动、高管薪酬" },
  "5.03": { en: "Charter or bylaw amendment, or fiscal year change", zh: "章程修订或财年变更" },
  "5.05": { en: "Code of ethics change or waiver", zh: "道德准则修订或豁免" },
  "5.07": { en: "Shareholder vote results", zh: "股东投票结果" },
  "7.01": { en: "Regulation FD disclosure", zh: "公平披露（Regulation FD）" },
  "8.01": { en: "Other events", zh: "其他事项" },
  "9.01": { en: "Financial statements and exhibits", zh: "财务报表及附件" },
};

/** A form's label, or the form code itself when the table does not name it. */
export function formLabel(form: string, lang: Lang): string {
  return Object.hasOwn(FORM_LABELS, form) ? FORM_LABELS[form][lang] : form;
}

const ITEM = /^\d{1,2}\.\d{2}$/;

/**
 * An 8-K's items by name, in EDGAR's order: "9.01" (the exhibits) only when it is the one item; an item the
 * table does not name reads "Item 6.01" / "第 6.01 项"; anything that is not an item number is skipped.
 */
export function itemLabels(items: string, lang: Lang): string[] {
  const codes = [...new Set(items.split(",").map((s) => s.trim()))].filter((s) => ITEM.test(s));
  const shown = codes.length > 1 ? codes.filter((c) => c !== "9.01") : codes;
  return shown.map((c) => (Object.hasOwn(ITEM_LABELS, c) ? ITEM_LABELS[c][lang] : lang === "zh" ? `第 ${c} 项` : `Item ${c}`));
}

export type DeadlineState = "filedOnTime" | "filedInExtension" | "filedLate" | "upcoming" | "extended" | "overdue";

/** One quarterly or annual report's SEC deadline (a rule, never the company's announcement). */
export interface TrackedDeadline {
  ticker: string;
  form: "10-Q" | "10-K";
  periodEnd: string;
  dueDate: string;
  /** Set when a late-filing notice for this report has its Part II box checked. */
  extendedDue: string | null;
  noticeAccession: string | null;
  filedAccession: string | null;
  filedDate: string | null;
}

/** The contract's deadline states (section 4); `today` is the ET day. */
export function deadlineState(
  d: Pick<TrackedDeadline, "dueDate" | "extendedDue" | "filedDate">,
  today: string,
): DeadlineState {
  if (d.filedDate) {
    if (d.filedDate <= d.dueDate) return "filedOnTime";
    return d.extendedDue && d.filedDate <= d.extendedDue ? "filedInExtension" : "filedLate";
  }
  if (today <= d.dueDate) return "upcoming";
  return d.extendedDue && today <= d.extendedDue ? "extended" : "overdue";
}

/** The date an unfiled report is due by: the extended date when there is one. */
export const effectiveDue = (d: TrackedDeadline): string => d.extendedDue ?? d.dueDate;

/** What code read from a late-filing notice; each field null when the notice did not state it in a known shape. */
export interface TrackedNotice {
  lateForm: string | null;
  periodEnd: string | null;
  seeksExtension: boolean | null;
  changeExpected: boolean | null;
  /** Part III, the company's own words, lines separated by "\n". Plain text. */
  reason: string | null;
  reasonCut: boolean;
}

/** The metrics of a report's table, in the order it shows them. */
const METRICS = ["revenue", "gross_profit", "operating_income", "net_income", "eps_diluted"] as const;

export interface ReportFigure {
  start: string;
  end: string;
  /** In the row's unit, as tagged: dollars, not thousands. May be negative. */
  value: number;
  /** A fourth quarter PreBell computed: the fiscal year less its first nine months. */
  derived: boolean;
}

export interface FigureSpan {
  current: ReportFigure;
  previous: ReportFigure | null;
  yearAgo: ReportFigure | null;
}

export interface FigureRow {
  metric: (typeof METRICS)[number];
  unit: "USD" | "USD/shares";
  quarter: FigureSpan | null;
  /** The fiscal year: a 10-K only. */
  year: FigureSpan | null;
}

export interface TrackedFiling {
  accession: string;
  ticker: string;
  form: string;
  /** An 8-K's item numbers as EDGAR lists them (`2.02,9.01`); empty otherwise. */
  items: string;
  filingDate: string | null;
  /** When EDGAR accepted it (RFC 3339, UTC). */
  acceptedAt: string;
  period: string | null;
  /** The filing's index page on www.sec.gov, or null. */
  indexUrl: string | null;
  /** Set for a late-filing notice once read. */
  notice: TrackedNotice | null;
  /** An 8-K's item text, the company's own words, lines separated by "\n". Plain text. Null when not read. */
  text: { body: string; cut: boolean } | null;
  /** The deadline row this filing met (a 10-Q or 10-K) or covers (a late-filing notice). */
  deadline: TrackedDeadline | null;
  /** PreBell's earnings check for this accession, when one is published in the page's language. */
  postSlug: string | null;
  /** A 10-Q's or 10-K's figures beside earlier ones (never an amendment's). Null when not stored; never empty. */
  figures: FigureRow[] | null;
}

export interface EarningsDate {
  ticker: string;
  date: string;
  slot: "bmo" | "amc" | "unknown";
  status: "unconfirmed" | "confirmed" | "reported";
}

/** One line in "Dates ahead": an earnings report date, or an unfiled report's SEC deadline. */
export type DateAhead =
  | { kind: "earnings"; date: string; ticker: string; earnings: EarningsDate }
  | { kind: "deadline"; date: string; ticker: string; deadline: TrackedDeadline; extended: boolean };

/** Why a company is flagged: a report past its deadline (extended or overdue), or a recent late-filing notice. */
export type CompanyFlag =
  | {
      kind: "extended" | "overdue";
      deadline: TrackedDeadline;
      /** Overdue only: when a late-filing notice for the report was filed, if one was. */
      noticeDate: string | null;
    }
  | {
      kind: "notice";
      form: string;
      filingDate: string;
      /** When the report the notice covers was filed, once it is. */
      reportFiled: string | null;
      notice: TrackedNotice | null;
      indexUrl: string | null;
    };

export interface CompanySummary {
  ticker: string;
  name: string | null;
  /** The next earnings report not yet reported, from today on. */
  nextReport: EarningsDate | null;
  /** The earliest unfiled report due from today on (its extended date when there is one). */
  nextDeadline: TrackedDeadline | null;
  flag: CompanyFlag | null;
}

export interface Watchlist {
  companies: CompanySummary[];
  ahead: DateAhead[];
  /** Newest first by acceptance, at most 40. */
  filings: TrackedFiling[];
}

/** How far ahead "Dates ahead" looks. */
export const AHEAD_DAYS = 120;
/** How many filings "Recent filings" shows. */
export const RECENT_FILINGS = 40;
/** A late-filing notice flags its company for this many days. */
export const NOTICE_FLAG_DAYS = 30;

const NOTICE_FORMS = ["NT 10-K", "NT 10-Q"];
const SLUG = /^[a-z0-9][a-z0-9-]*$/;

const str = (v: unknown): string | null => (typeof v === "string" && v.trim() !== "" ? v : null);
const date = (v: unknown): string | null => (typeof v === "string" && isDate(v) ? v : null);
const flag = (v: unknown): boolean | null => (v === 1 ? true : v === 0 ? false : null);
const instant = (v: unknown): string | null => {
  const s = str(v);
  return s && /^\d{4}-\d{2}-\d{2}T/.test(s) && !Number.isNaN(Date.parse(s)) ? s : null;
};

/** True for the error D1 (and SQLite) gives for a tracked_* table before its migration. */
const isMissingTable = (e: unknown): boolean =>
  /no such table: tracked_/.test(String(e instanceof Error ? e.message : (e as { message?: unknown } | null)?.message ?? e));

/** `read()`, or `empty` when its watchlist table does not exist yet; any other error is thrown. */
async function unlessMissing<T>(read: () => Promise<T>, empty: T): Promise<T> {
  try {
    return await read();
  } catch (e) {
    if (isMissingTable(e)) return empty;
    throw e;
  }
}

interface DeadlineRow {
  ticker: unknown;
  form: unknown;
  period_end: unknown;
  due_date: unknown;
  extended_due: unknown;
  notice_accession: unknown;
  filed_accession: unknown;
  filed_date: unknown;
}

export function toDeadline(r: DeadlineRow): TrackedDeadline | null {
  const ticker = str(r.ticker);
  const periodEnd = date(r.period_end);
  const dueDate = date(r.due_date);
  if (!ticker || (r.form !== "10-Q" && r.form !== "10-K") || !periodEnd || !dueDate) return null;
  const filedDate = date(r.filed_date);
  return {
    ticker,
    form: r.form,
    periodEnd,
    dueDate,
    extendedDue: date(r.extended_due),
    noticeAccession: str(r.notice_accession),
    filedAccession: filedDate ? str(r.filed_accession) : null,
    filedDate,
  };
}

const obj = (v: unknown): Record<string, unknown> | null =>
  v !== null && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : null;

function toFigure(v: unknown): ReportFigure | null {
  const o = obj(v);
  const start = date(o?.start);
  const end = date(o?.end);
  if (!o || !start || !end || typeof o.value !== "number" || !Number.isFinite(o.value)) return null;
  return { start, end, value: o.value, derived: o.derived === true };
}

function toSpan(v: unknown): FigureSpan | null {
  const o = obj(v);
  const current = toFigure(o?.current);
  return o && current ? { current, previous: toFigure(o.previous), yearAgo: toFigure(o.year_ago) } : null;
}

/** A stored table's rows in the page's order, or null when none is left (contract section 8). */
export function toFigures(raw: unknown, form: "10-Q" | "10-K"): FigureRow[] | null {
  let table: Record<string, unknown> | null = null;
  try {
    table = typeof raw === "string" ? obj(JSON.parse(raw)) : null;
  } catch {
    return null;
  }
  if (table?.v !== 1 || !Array.isArray(table.rows)) return null;
  const stored: unknown[] = table.rows;
  const rows = METRICS.flatMap((metric): FigureRow[] => {
    const unit = metric === "eps_diluted" ? "USD/shares" : "USD";
    for (const row of stored) {
      const r = obj(row);
      if (!r || r.metric !== metric || r.unit !== unit) continue;
      const quarter = toSpan(r.quarter);
      // A 10-Q's table is its quarter alone; a year stands beside the previous year only.
      const year = form === "10-K" ? toSpan(r.year) : null;
      if (quarter || year) return [{ metric, unit, quarter, year: year && { ...year, yearAgo: null } }];
    }
    return [];
  });
  return rows.length > 0 ? rows : null;
}

interface FilingRow {
  accession: unknown;
  ticker: unknown;
  form: unknown;
  items: unknown;
  filing_date: unknown;
  accepted_at: unknown;
  period: unknown;
  index_url: unknown;
  post_slug: unknown;
  n_accession: unknown;
  late_form: unknown;
  period_end: unknown;
  seeks_extension: unknown;
  change_expected: unknown;
  reason: unknown;
  reason_cut: unknown;
  body: unknown;
  body_cut: unknown;
}

/** `figures` is each report's stored table (JSON) by accession. */
export function toFiling(
  r: FilingRow,
  deadlines: TrackedDeadline[],
  figures: ReadonlyMap<string, unknown> = new Map(),
): TrackedFiling | null {
  const accession = str(r.accession);
  const ticker = str(r.ticker);
  const form = str(r.form);
  const acceptedAt = instant(r.accepted_at);
  if (!accession || !ticker || !form || !acceptedAt) return null;
  const slug = str(r.post_slug);
  const body = str(r.body);
  const notice: TrackedNotice | null = str(r.n_accession)
    ? {
        lateForm: str(r.late_form),
        periodEnd: date(r.period_end),
        seeksExtension: flag(r.seeks_extension),
        changeExpected: flag(r.change_expected),
        reason: str(r.reason),
        reasonCut: r.reason_cut === 1,
      }
    : null;
  return {
    accession,
    ticker,
    form,
    items: typeof r.items === "string" ? r.items : "",
    filingDate: date(r.filing_date),
    acceptedAt,
    period: date(r.period),
    indexUrl: secUrl(r.index_url),
    notice,
    text: body ? { body, cut: r.body_cut === 1 } : null,
    deadline:
      deadlines.find((d) => d.filedAccession === accession) ??
      (NOTICE_FORMS.includes(form) ? (deadlines.find((d) => d.noticeAccession === accession) ?? null) : null),
    postSlug: slug && SLUG.test(slug) ? slug : null,
    figures: form === "10-Q" || form === "10-K" ? toFigures(figures.get(accession), form) : null,
  };
}

const placeholders = (n: number) => Array.from({ length: n }, () => "?").join(",");

/** The tracked companies' earnings dates from `from` to `to` (ET dates), quarantined ones left out: one read. */
async function readEarnings(db: D1Like, from: string, to: string): Promise<EarningsDate[]> {
  const { results } = await db
    .prepare(
      `SELECT ticker, report_date, time_slot, status FROM earnings_calendar
       WHERE ticker IN (${placeholders(TRACKED_TICKERS.length)}) AND report_date BETWEEN ? AND ?
         AND status IN ('unconfirmed','confirmed','reported')
       ORDER BY report_date, ticker`,
    )
    .bind(...TRACKED_TICKERS, from, to)
    .all<{ ticker: string; report_date: string; time_slot: string; status: string }>();
  return results.flatMap((r) => {
    const d = date(r.report_date);
    if (!d || !TRACKED_TICKERS.includes(r.ticker)) return [];
    const slot = r.time_slot === "bmo" || r.time_slot === "amc" ? r.time_slot : "unknown";
    return [{ ticker: r.ticker, date: d, slot, status: r.status as EarningsDate["status"] }];
  });
}

/** Every deadline row of the tracked companies (a handful each: the generator keeps about 500 days of periods). */
async function readDeadlines(db: D1Like): Promise<TrackedDeadline[]> {
  const { results } = await db
    .prepare(
      `SELECT ticker, form, period_end, due_date, extended_due, notice_accession, filed_accession, filed_date
       FROM tracked_deadlines WHERE ticker IN (${placeholders(TRACKED_TICKERS.length)})
       ORDER BY ticker, period_end, form`,
    )
    .bind(...TRACKED_TICKERS)
    .all<DeadlineRow>();
  return results.flatMap((r) => toDeadline(r) ?? []);
}

/** The tracked companies' finished figures tables (JSON), one per 10-Q or 10-K, by accession. */
async function readFigures(db: D1Like): Promise<Map<string, unknown>> {
  const { results } = await db
    .prepare(
      `SELECT accession, figures FROM tracked_figures
       WHERE state = 'done' AND ticker IN (${placeholders(TRACKED_TICKERS.length)})`,
    )
    .bind(...TRACKED_TICKERS)
    .all<{ accession: string; figures: unknown }>();
  return new Map(results.map((r) => [r.accession, r.figures]));
}

// The page's earnings check for a filing: its run's post, shown when its English text is published and the page's
// language is published (or pending in Chinese, as the post page then shows the "coming soon" notice). Binds
// `lang`.
const POST_FOR_ACCESSION = `(SELECT MIN(p.slug) FROM earnings_filings ef
    CROSS JOIN posts p ON p.run_key = ef.run_key
    CROSS JOIN post_translations en ON en.post_id = p.id AND en.lang = 'en' AND en.status = 'published'
    CROSS JOIN post_translations t ON t.post_id = p.id AND t.lang = ?
      AND (t.status = 'published' OR (t.lang = 'zh' AND t.status = 'pending'))
    WHERE ef.accession = f.accession)`;

/**
 * The latest 40 filings by acceptance, plus any late-filing notice accepted since `noticesSince` (for the
 * companies' flags; older than the 40 only when a company files a great deal), each with its notice, its 8-K
 * text and its earnings check: one read. `+ticker` keeps SQLite off the ticker index, so both parts walk the acceptance index
 * (newest first, stopping at 40) instead of reading every tracked filing and sorting.
 */
async function readFilings(db: D1Like, lang: Lang, noticesSince: string): Promise<FilingRow[]> {
  const tickers = placeholders(TRACKED_TICKERS.length);
  const { results } = await db
    .prepare(
      `SELECT f.accession, f.ticker, f.form, f.items, f.filing_date, f.accepted_at, f.period, f.index_url,
         ${POST_FOR_ACCESSION} AS post_slug,
         n.accession AS n_accession, n.late_form, n.period_end, n.seeks_extension, n.change_expected, n.reason,
         n.reason_cut, x.body, x.body_cut
       FROM (
         SELECT accession FROM (
           SELECT accession FROM tracked_filings WHERE +ticker IN (${tickers})
           ORDER BY accepted_at DESC LIMIT ${RECENT_FILINGS})
         UNION ALL
         SELECT accession FROM tracked_filings
         WHERE accepted_at >= ? AND form IN ('NT 10-K','NT 10-Q') AND +ticker IN (${tickers})
       ) k
       CROSS JOIN tracked_filings f ON f.accession = k.accession
       LEFT JOIN tracked_notices n ON n.accession = f.accession
       LEFT JOIN tracked_texts x ON x.accession = f.accession
       ORDER BY f.accepted_at DESC, f.accession DESC`,
    )
    .bind(lang, ...TRACKED_TICKERS, noticesSince, ...TRACKED_TICKERS)
    .all<FilingRow>();
  return results;
}

/** Which tracked company comes first: list order. */
const listOrder = (ticker: string) => {
  const i = TRACKED_TICKERS.indexOf(ticker);
  return i < 0 ? TRACKED_TICKERS.length : i;
};

/** "Dates ahead": earnings dates and unfiled reports' deadlines from `today` to `last`, by date, earnings first. */
export function datesAhead(earnings: EarningsDate[], deadlines: TrackedDeadline[], today: string, last: string): DateAhead[] {
  const out: DateAhead[] = [
    ...earnings
      .filter((e) => e.date >= today && e.date <= last)
      .map((e): DateAhead => ({ kind: "earnings", date: e.date, ticker: e.ticker, earnings: e })),
    ...deadlines
      .filter((d) => !d.filedDate && effectiveDue(d) >= today && effectiveDue(d) <= last)
      .map((d): DateAhead => ({ kind: "deadline", date: effectiveDue(d), ticker: d.ticker, deadline: d, extended: d.extendedDue !== null })),
  ];
  const rank = (a: DateAhead) => (a.kind === "earnings" ? 0 : 1);
  return out.sort((a, b) => a.date.localeCompare(b.date) || rank(a) - rank(b) || listOrder(a.ticker) - listOrder(b.ticker));
}

/** One summary per tracked company, in list order. */
export function companySummaries(
  earnings: EarningsDate[],
  deadlines: TrackedDeadline[],
  filings: TrackedFiling[],
  today: string,
): CompanySummary[] {
  const noticeSince = addDays(today, -NOTICE_FLAG_DAYS);
  return TRACKED_TICKERS.map((ticker) => {
    const own = deadlines.filter((d) => d.ticker === ticker && !d.filedDate);
    const nextDeadline =
      own.filter((d) => effectiveDue(d) >= today).sort((a, b) => effectiveDue(a).localeCompare(effectiveDue(b)))[0] ?? null;
    // A report past its deadline comes first (overdue before extended); else the newest recent notice.
    const late = own
      .map((d) => ({ d, state: deadlineState(d, today) }))
      .filter((x) => x.state === "overdue" || x.state === "extended")
      .sort((a, b) => Number(b.state === "overdue") - Number(a.state === "overdue") || a.d.dueDate.localeCompare(b.d.dueDate))[0];
    const notice = filings.find(
      (f) => f.ticker === ticker && NOTICE_FORMS.includes(f.form) && f.filingDate !== null && f.filingDate >= noticeSince,
    );
    const flag: CompanyFlag | null = late
      ? {
          kind: late.state as "overdue" | "extended",
          deadline: late.d,
          noticeDate:
            (late.state === "overdue" &&
              late.d.noticeAccession &&
              filings.find((f) => f.accession === late.d.noticeAccession)?.filingDate) ||
            null,
        }
      : notice
        ? {
            kind: "notice",
            form: notice.form,
            filingDate: notice.filingDate!,
            reportFiled: notice.deadline?.filedDate ?? null,
            notice: notice.notice,
            indexUrl: notice.indexUrl,
          }
        : null;
    return {
      ticker,
      name: companyName(ticker),
      nextReport: earnings.find((e) => e.ticker === ticker && e.date >= today && e.status !== "reported") ?? null,
      nextDeadline,
      flag,
    };
  });
}

/**
 * Everything the watchlist page shows, in four D1 reads run together: the earnings dates, the deadline rows, the
 * latest filings with their notices and earnings checks, and the reports' figures. `today` is the ET day.
 */
export async function loadWatchlist(db: D1Like, lang: Lang, today: string): Promise<Watchlist> {
  const last = addDays(today, AHEAD_DAYS);
  // A day's margin: the notice flag is by filing date (an ET day), the read by acceptance instant (UTC).
  const noticesSince = `${addDays(today, -NOTICE_FLAG_DAYS - 1)}T00:00:00Z`;
  const [earnings, deadlines, rows, figures] = await Promise.all([
    readEarnings(db, today, last),
    unlessMissing(() => readDeadlines(db), []),
    unlessMissing(() => readFilings(db, lang, noticesSince), []),
    unlessMissing(() => readFigures(db), new Map<string, unknown>()),
  ]);
  // A recent notice among the latest 40 comes back twice (UNION ALL keeps each part on the acceptance index).
  const seen = new Set<unknown>();
  const all = rows
    .filter((r) => !seen.has(r.accession) && seen.add(r.accession))
    .flatMap((r) => toFiling(r, deadlines, figures) ?? []);
  return {
    companies: companySummaries(earnings, deadlines, all, today),
    ahead: datesAhead(earnings, deadlines, today, last),
    filings: all.slice(0, RECENT_FILINGS),
  };
}
