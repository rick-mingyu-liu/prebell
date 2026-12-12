import { readFileSync } from "node:fs";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  companySummaries,
  datesAhead,
  deadlineState,
  formLabel,
  itemLabels,
  loadWatchlist,
  toFiling,
  TRACKED_TICKERS,
  type TrackedDeadline,
} from "../src/lib/tracked";
import type { D1Like } from "../src/lib/posts";
import { translator } from "../src/lib/translator";
import { memoryD1 } from "./d1";
import { BODY_FIRST, EARNINGS_SEED, NO_TRACKED_TABLES, NOW, REASON_FILLER, REASON_FIRST, SEED, TODAY } from "./trackedseed";

const env = vi.hoisted(() => ({ db: null as unknown, locale: "en" as string }));
vi.mock("@/lib/db", () => ({ getDb: () => env.db }));
vi.mock("next-intl/server", () => ({
  setRequestLocale: (l: string) => {
    env.locale = l;
  },
  getTranslations: async (arg?: string | { locale: string; namespace?: string }) => {
    const ns = typeof arg === "string" ? arg : arg?.namespace;
    const t = translator((typeof arg === "object" ? arg.locale : env.locale) as "en" | "zh");
    return ns ? (k: string, v?: Record<string, unknown>) => t(`${ns}.${k}` as never, v as never) : t;
  },
}));

const { default: WatchlistPage, generateMetadata } = await import("../src/app/[locale]/watchlist/page");

const props = (locale: string) => ({ params: Promise.resolve({ locale }), searchParams: Promise.resolve({}) }) as never;

const at = (instant: string) => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(new Date(instant));
};
afterEach(() => {
  vi.useRealTimers();
});

const deadline = (over: Partial<TrackedDeadline> = {}): TrackedDeadline => ({
  ticker: "NVDA",
  form: "10-Q",
  periodEnd: "2026-10-25",
  dueDate: "2026-12-04",
  extendedDue: null,
  noticeAccession: null,
  filedAccession: null,
  filedDate: null,
  ...over,
});

describe("the tracked list", () => {
  it("matches crates/core/data/tracked.tsv, in order", () => {
    const tsv = readFileSync(new URL("../../../crates/core/data/tracked.tsv", import.meta.url), "utf8");
    const tickers = tsv
      .split("\n")
      .filter((l) => l.trim() !== "" && !l.startsWith("#"))
      .map((l) => l.split("\t")[0].trim())
      // The header row, when the file has one.
      .filter((t) => t !== "ticker");
    expect(TRACKED_TICKERS).toEqual(tickers);
  });
});

describe("deadline states (contract section 4)", () => {
  it("Nvidia's 10-Q for the quarter ended 2026-10-25: due Dec 4, extended to Dec 9, filed Dec 9", () => {
    const d = deadline({ extendedDue: "2026-12-09", filedDate: "2026-12-09", filedAccession: "0001045810-26-000101" });
    expect(deadlineState(d, TODAY)).toBe("filedInExtension");
    // Before it was filed: extended from Dec 5 through Dec 9, overdue after.
    const open = { ...d, filedDate: null, filedAccession: null };
    expect(deadlineState(open, "2026-12-04")).toBe("upcoming");
    expect(deadlineState(open, "2026-12-05")).toBe("extended");
    expect(deadlineState(open, "2026-12-09")).toBe("extended");
    expect(deadlineState(open, "2026-12-10")).toBe("overdue");
  });

  it("filed on time, late, upcoming and overdue without an extension", () => {
    expect(deadlineState(deadline({ filedDate: "2026-12-04" }), TODAY)).toBe("filedOnTime");
    expect(deadlineState(deadline({ filedDate: "2026-11-20" }), TODAY)).toBe("filedOnTime");
    expect(deadlineState(deadline({ filedDate: "2026-12-05" }), TODAY)).toBe("filedLate");
    expect(deadlineState(deadline({ filedDate: "2026-12-10", extendedDue: "2026-12-09" }), TODAY)).toBe("filedLate");
    expect(deadlineState(deadline(), "2026-12-04")).toBe("upcoming");
    expect(deadlineState(deadline(), "2026-12-05")).toBe("overdue");
  });
});

describe("labels", () => {
  it("names forms from the contract's table, and keeps an unknown form's code", () => {
    expect(formLabel("10-Q", "en")).toBe("Quarterly report (10-Q)");
    expect(formLabel("NT 10-Q", "zh")).toBe("季度报告延期提交通知（NT 10-Q）");
    expect(formLabel("S-4", "en")).toBe("Registration statement for a merger or exchange (S-4)");
    expect(formLabel("constructor", "en")).toBe("constructor");
    expect(formLabel("20-F", "zh")).toBe("20-F");
  });

  it("names 8-K items; 9.01 only alone; an unknown item by number; junk skipped", () => {
    expect(itemLabels("5.02", "en")).toEqual(["Director or officer change, or executive pay"]);
    expect(itemLabels("2.02,9.01", "en")).toEqual(["Results of operations"]);
    expect(itemLabels("2.02,9.01", "zh")).toEqual(["经营业绩"]);
    expect(itemLabels("9.01", "en")).toEqual(["Financial statements and exhibits"]);
    expect(itemLabels("6.01,9.01", "en")).toEqual(["Item 6.01"]);
    expect(itemLabels("6.01", "zh")).toEqual(["第 6.01 项"]);
    expect(itemLabels("1.01, 2.03,9.01", "en")).toEqual(["Entered a material agreement", "Took on a material financial obligation"]);
    expect(itemLabels("", "en")).toEqual([]);
    expect(itemLabels("constructor,<b>,2.02", "en")).toEqual(["Results of operations"]);
  });
});

describe("lenient rows", () => {
  const row = {
    accession: "0001045810-26-000101",
    ticker: "NVDA",
    form: "10-Q",
    items: "",
    filing_date: "2026-12-09",
    accepted_at: "2026-12-09T21:41:29Z",
    period: "2026-10-25",
    index_url: "https://www.sec.gov/Archives/edgar/data/1045810/000104581026000101/0001045810-26-000101-index.htm",
    post_slug: null,
    n_accession: null,
    late_form: null,
    period_end: null,
    seeks_extension: null,
    change_expected: null,
    reason: null,
    reason_cut: 0,
    body: null,
    body_cut: null,
  };

  it("keeps a filing link only on https://www.sec.gov/", () => {
    expect(toFiling(row, [])?.indexUrl).toBe(row.index_url);
    for (const bad of [
      "https://evil.example/Archives/x-index.htm",
      "https://www.sec.gov.evil.example/x",
      "http://www.sec.gov/Archives/x",
      "https://user@www.sec.gov/x",
      "https://www.sec.gov:8443/x",
      "javascript:alert(1)",
      null,
    ])
      expect(toFiling({ ...row, index_url: bad }, [])?.indexUrl, String(bad)).toBeNull();
  });

  it("reads a malformed optional field as absent and drops a row without its keys", () => {
    const f = toFiling({ ...row, period: "2026-13-40", post_slug: "../x", filing_date: 7 }, []);
    expect(f?.period).toBeNull();
    expect(f?.postSlug).toBeNull();
    expect(f?.filingDate).toBeNull();
    expect(toFiling({ ...row, accepted_at: "yesterday" }, [])).toBeNull();
    expect(toFiling({ ...row, accession: "" }, [])).toBeNull();
    // A notice's flags read as unknown unless 0 or 1.
    const n = toFiling({ ...row, form: "NT 10-Q", n_accession: row.accession, seeks_extension: 2, change_expected: 0, reason: "  " }, []);
    expect(n?.notice).toEqual({ lateForm: null, periodEnd: null, seeksExtension: null, changeExpected: false, reason: null, reasonCut: false });
    // An 8-K's text: absent unless a non-empty string; cut only when the flag is 1.
    expect(f?.text).toBeNull();
    expect(toFiling({ ...row, form: "8-K", body: "  ", body_cut: 1 }, [])?.text).toBeNull();
    expect(toFiling({ ...row, form: "8-K", body: 7 }, [])?.text).toBeNull();
    expect(toFiling({ ...row, form: "8-K", body: "Item 8.01 Other Events.", body_cut: 1 }, [])?.text).toEqual({
      body: "Item 8.01 Other Events.",
      cut: true,
    });
    expect(toFiling({ ...row, form: "8-K", body: "Item 8.01 Other Events.", body_cut: "1" }, [])?.text?.cut).toBe(false);
  });
});

describe("loadWatchlist", () => {
  it("reads the page in three D1 queries", async () => {
    const db = memoryD1(SEED);
    const prepare = vi.spyOn(db, "prepare");
    await loadWatchlist(db, "en", TODAY);
    expect(prepare).toHaveBeenCalledTimes(3);
  });

  it("joins each filing with its notice, its deadline row and its earnings check", async () => {
    const w = await loadWatchlist(memoryD1(SEED), "en", TODAY);
    expect(w.filings.map((f) => [f.accession, f.form])).toEqual([
      ["0001045810-26-000101", "10-Q"],
      ["0001045810-26-000100", "8-K"],
      ["0001045810-26-000095", "NT 10-Q"],
      ["0001045810-26-000090", "8-K"],
      ["0001045810-26-000088", "8-K"],
    ]);
    const [q, , nt, , results] = w.filings;
    expect(q.deadline).toMatchObject({ form: "10-Q", periodEnd: "2026-10-25", dueDate: "2026-12-04", extendedDue: "2026-12-09", filedDate: "2026-12-09" });
    expect(q.notice).toBeNull();
    expect(nt.deadline?.filedAccession).toBe("0001045810-26-000101");
    expect(nt.notice).toEqual({
      lateForm: "10-Q",
      periodEnd: "2026-10-25",
      seeksExtension: true,
      changeExpected: true,
      reason: `${REASON_FIRST}\n${REASON_FILLER}`,
      reasonCut: true,
    });
    expect(results.postSlug).toBe("earnings-nvda-2026-11-17");
    // A pending Chinese translation still has its page (the "coming soon" notice); a missing one does not.
    expect((await loadWatchlist(memoryD1(SEED), "zh", TODAY)).filings[4].postSlug).toBe("earnings-nvda-2026-11-17");
    const noZh = memoryD1(`${SEED}\nDELETE FROM post_translations WHERE lang = 'zh';`);
    expect((await loadWatchlist(noZh, "zh", TODAY)).filings[4].postSlug).toBeNull();
  });

  it("lists the dates ahead: earnings dates and unfiled reports' deadlines for 120 days, earnings first on a day", async () => {
    const w = await loadWatchlist(memoryD1(SEED), "en", TODAY);
    expect(w.ahead.map((a) => [a.date, a.ticker, a.kind])).toEqual([
      ["2027-01-27", "TSLA", "earnings"],
      ["2027-01-27", "META", "earnings"],
      ["2027-02-24", "NVDA", "earnings"],
      ["2027-03-01", "TSLA", "deadline"],
      ["2027-03-01", "META", "deadline"],
      ["2027-03-31", "SPCX", "deadline"],
      ["2027-04-01", "NVDA", "deadline"],
    ]);
    // 120 days on, Apr 1 falls outside.
    expect((await loadWatchlist(memoryD1(SEED), "en", "2026-12-01")).ahead.map((a) => a.date)).not.toContain("2027-04-01");
  });

  it("summarises each company in list order, flagging Nvidia's late-filing notice for 30 days", async () => {
    const w = await loadWatchlist(memoryD1(SEED), "en", TODAY);
    expect(w.companies.map((c) => [c.ticker, c.name, c.nextReport?.date ?? null, c.nextDeadline?.dueDate ?? null, c.flag?.kind ?? null])).toEqual([
      ["NVDA", "Nvidia", "2027-02-24", "2027-04-01", "notice"],
      ["TSLA", "Tesla", "2027-01-27", "2027-03-01", null],
      ["META", "Meta Platforms", "2027-01-27", "2027-03-01", null],
      ["SPCX", "SpaceX", null, "2027-03-31", null],
    ]);
    expect(w.companies[0].flag).toMatchObject({
      kind: "notice",
      form: "NT 10-Q",
      filingDate: "2026-12-04",
      reportFiled: "2026-12-09",
    });
    // On Jan 4 the notice is 31 days old.
    expect((await loadWatchlist(memoryD1(SEED), "en", "2027-01-03")).companies[0].flag?.kind).toBe("notice");
    expect((await loadWatchlist(memoryD1(SEED), "en", "2027-01-04")).companies[0].flag).toBeNull();
  });

  it("shows the latest 40 filings, and still flags a recent notice the 40 push out", async () => {
    // Sixty newer Tesla 8-Ks on Dec 10: Nvidia's filings all fall outside the latest 40.
    const bulk = `WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 60)
      INSERT INTO tracked_filings (accession, ticker, cik, form, items, filing_date, accepted_at, period, index_url, read_state, first_seen_at)
      SELECT printf('0001318605-26-%06d', i), 'TSLA', 1318605, '8-K', '8.01', '2026-12-10',
        strftime('%Y-%m-%dT%H:%M:%SZ', '2026-12-10T12:00:00Z', '+' || i || ' minutes'), NULL, 'https://www.sec.gov/x', 'none', '2026-12-10T12:00:00Z'
      FROM n;`;
    const w = await loadWatchlist(memoryD1(`${SEED}\n${bulk}`), "en", TODAY);
    expect(w.filings).toHaveLength(40);
    expect(w.filings[0].accession).toBe("0001318605-26-000060");
    expect(w.filings[39].accession).toBe("0001318605-26-000021");
    expect(w.filings.every((f, i) => i === 0 || f.acceptedAt <= w.filings[i - 1].acceptedAt)).toBe(true);
    expect(w.companies[0].flag).toMatchObject({ kind: "notice", form: "NT 10-Q", filingDate: "2026-12-04" });
  });

  it("flags a report past its deadline, overdue before extended, and shows the extended date ahead", () => {
    const extended = deadline({ extendedDue: "2026-12-09", noticeAccession: "0001045810-26-000095" });
    const overdue = deadline({ form: "10-K", periodEnd: "2026-01-25", dueDate: "2026-03-17" });
    expect(companySummaries([], [extended], [], "2026-12-07")[0].flag).toEqual({ kind: "extended", deadline: extended, noticeDate: null });
    expect(companySummaries([], [extended, overdue], [], "2026-12-07")[0].flag).toEqual({
      kind: "overdue",
      deadline: overdue,
      noticeDate: null,
    });
    expect(companySummaries([], [extended], [], "2026-12-07")[0].nextDeadline).toEqual(extended);
    expect(datesAhead([], [extended], "2026-12-07", "2027-04-06")).toEqual([
      { kind: "deadline", date: "2026-12-09", ticker: "NVDA", deadline: extended, extended: true },
    ]);
  });

  it("before migration 0010: the earnings dates and no filings, in the same three queries", async () => {
    const db = memoryD1(`${EARNINGS_SEED}\n${NO_TRACKED_TABLES}`);
    const w = await loadWatchlist(db, "en", TODAY);
    expect(w.filings).toEqual([]);
    expect(w.companies.map((c) => [c.ticker, c.nextReport?.date ?? null, c.nextDeadline, c.flag])).toEqual([
      ["NVDA", "2027-02-24", null, null],
      ["TSLA", "2027-01-27", null, null],
      ["META", "2027-01-27", null, null],
      ["SPCX", null, null, null],
    ]);
    expect(w.ahead.map((a) => a.kind)).toEqual(["earnings", "earnings", "earnings"]);
  });

  it("treats D1's missing-table error (thrown on run) the same, and surfaces every other error", async () => {
    const base = memoryD1(SEED);
    const failing = (message: string, match: RegExp): D1Like => ({
      prepare(sql: string) {
        if (!match.test(sql)) return base.prepare(sql);
        const stmt = {
          bind: () => stmt,
          first: async () => Promise.reject(new Error(message)),
          all: async () => Promise.reject(new Error(message)),
        };
        return stmt as never;
      },
    });
    const d1Missing = failing("D1_ERROR: no such table: tracked_filings: SQLITE_ERROR", /tracked_/);
    expect((await loadWatchlist(d1Missing, "en", TODAY)).filings).toEqual([]);
    await expect(loadWatchlist(failing("D1_ERROR: Network connection lost.", /tracked_filings/), "en", TODAY)).rejects.toThrow(
      "Network connection lost",
    );
    await expect(loadWatchlist(failing("no such table: earnings_calendar", /earnings_calendar/), "en", TODAY)).rejects.toThrow();
  });
});

describe("the watchlist page", () => {
  beforeEach(() => at(NOW));

  const render = async (locale: "en" | "zh", seed = SEED) => {
    env.db = memoryD1(seed);
    return renderToStaticMarkup(await WatchlistPage(props(locale)));
  };

  it("is unlisted: noindex, with both languages as alternates", async () => {
    for (const locale of ["en", "zh"]) {
      const m = await generateMetadata(props(locale));
      expect(m.robots).toEqual({ index: false });
      expect(m.alternates?.canonical).toBe(`/${locale}/watchlist`);
    }
    expect((await generateMetadata(props("en"))).title).toBe("Rick's watchlist");
    expect((await generateMetadata(props("zh"))).title).toBe("Rick 的关注列表");
  });

  it("shows the companies, the dates ahead and the filings in the paper column", async () => {
    const out = await render("en");
    // React hoists a preload link for each eager logo ahead of the page.
    expect(out.replace(/^(<link [^>]*\/>)+/, "").startsWith('<div class="list-page">')).toBe(true);
    expect(out).toContain("<h1>Rick&#x27;s watchlist</h1>");
    expect(out).toContain("A list of what he reads, not a recommendation.");
    // Companies, in list order, each linking its ticker page.
    const order = ["NVDA", "TSLA", "META", "SPCX"].map((t) => out.indexOf(`href="/en/t/${t}">${t}</a>`));
    expect(order.every((i, n) => i > 0 && (n === 0 || i > order[n - 1]))).toBe(true);
    expect(out).toContain('src="/logos/companies/NVDA.svg');
    expect(out).toContain('Next report: <time dateTime="2027-02-24">Feb 24, 2027</time> · After close · <span class="muted">Unconfirmed</span>');
    expect(out).toContain("Next SEC deadline: Annual report (10-K), due Apr 1, 2027");
    expect(out).toContain("Next report: no date yet");
    // The late report is on file by now, so the flag says so.
    expect(out).toContain(
      '<p class="watch-flag">Filed a late-filing notice (NT 10-Q) on Dec 4, 2026; the report followed on Dec 9, 2026.</p>',
    );
    // Dates ahead: a deadline is an SEC deadline, never "confirmed".
    expect(out).toContain("SEC deadline: Annual report (10-K), period ended Dec 31, 2026");
    expect(out).toContain("Earnings report · After close · <span>Confirmed</span>");
    // Filings: the ET acceptance time, the form in words, the 10-Q's deadline.
    expect(out).toContain('<time dateTime="2026-12-09T21:41:29Z">Dec 9, 4:41 PM ET</time>');
    expect(out).toContain('<p class="watch-form">Quarterly report (10-Q)</p>');
    expect(out).toContain("Period ended Oct 25, 2026. Due Dec 4; filed Dec 9, within the extension.");
    expect(out).toContain("Current report (8-K): Director or officer change, or executive pay</p>");
    expect(out).toContain("Current report (8-K): Results of operations</p>");
    expect(out).not.toContain("Financial statements and exhibits");
    expect(out).toContain('href="/en/p/earnings-nvda-2026-11-17">Read the earnings check →</a>');
    expect(out).toContain(
      'href="https://www.sec.gov/Archives/edgar/data/1045810/000104581026000101/0001045810-26-000101-index.htm" rel="noopener noreferrer">SEC filing ↗</a>',
    );
    // The notice: its report and period (not EDGAR's report date, the filing day), the extension, the change.
    expect(out).toContain(
      "Late report: Quarterly report (10-Q), period ended Oct 25, 2026. Says it will file by Dec 9, 2026. Expects a significant change in results from a year earlier.",
    );
    expect(out).not.toContain("Period ended Dec 4, 2026");
    expect(out).toContain('<p class="legend">Times US Eastern');
    expect(out).not.toMatch(/badge|class="tag"|lang-pill|sidebar/);
  });

  it("shows the notice's stated reason as plain text behind a disclosure, labelled and linked to the filing", async () => {
    const out = await render("en");
    const details = out.slice(out.indexOf("<details"), out.indexOf("</details>") + 10);
    expect(details).toContain("<summary>The company&#x27;s stated reason</summary>");
    expect(details).toContain("Quoted from the filing, in the company&#x27;s own words:");
    expect(details).toContain('href="https://www.sec.gov/Archives/edgar/data/1045810/000104581026000095/0001045810-26-000095-index.htm"');
    expect(details).toContain('<blockquote class="ipo-quote watch-reason">NVIDIA Corporation, or NVIDIA, is unable to file');
    // Markup in the text stays text.
    expect(details).toContain("&lt;b&gt;tags&lt;/b&gt; **stars** [link](javascript:alert(1))");
    expect(details).not.toContain("<b>");
    expect(details).not.toContain('href="javascript');
    expect(details).toContain("(continues in the filing)");
  });

  it("shows an 8-K's own text as plain text behind a disclosure, only where it was read", async () => {
    const out = await render("en");
    // One 8-K has its text stored; the others are listed without a disclosure.
    expect(out.match(/<summary>What the filing says<\/summary>/g)).toHaveLength(1);
    const at = out.indexOf("<summary>What the filing says</summary>");
    const details = out.slice(out.lastIndexOf("<details", at), out.indexOf("</details>", at) + 10);
    expect(details).toContain("Quoted from the filing, in the company&#x27;s own words:");
    expect(details).toContain('href="https://www.sec.gov/Archives/edgar/data/1045810/000104581026000090/0001045810-26-000090-index.htm"');
    expect(details).toContain(`<blockquote class="ipo-quote watch-reason">${BODY_FIRST}\n`);
    expect(details).toContain("&lt;i&gt;tags&lt;/i&gt; [link](javascript:alert(2))");
    expect(details).not.toContain("<i>");
    expect(details).not.toContain('href="javascript');
    expect(details).not.toContain("(continues in the filing)");
    expect(await render("zh")).toContain("<summary>文件原文</summary>");
  });

  it("in Chinese", async () => {
    const out = await render("zh");
    expect(out).toContain("<h1>Rick 的关注列表</h1>");
    expect(out).toContain("季度报告（10-Q）");
    expect(out).toContain("报告期截至2026年10月25日。截止日12月4日；12月9日提交，在延期期限内。");
    expect(out).toContain("重大事项报告（8-K）：董事或高管变动、高管薪酬");
    expect(out).toContain("延期的报告：季度报告（10-Q），报告期截至2026年10月25日。公司称最迟于2026年12月9日提交。");
    expect(out).toContain("<summary>公司陈述的理由</summary>");
    expect(out).toContain("12月9日 下午4:41（美东）");
    expect(out).toContain("SEC 截止日：年度报告（10-K），报告期截至2026年12月31日");
    expect(out).toContain('href="/zh/p/earnings-nvda-2026-11-17"');
    expect(out).not.toMatch(/Quarterly report|Next report/);
  });

  it("with empty tables: the companies with their earnings dates, and no filings tracked yet", async () => {
    const out = await render("en", EARNINGS_SEED);
    expect(out).toContain("No filings tracked yet.");
    expect(out).toContain('href="/en/t/SPCX">SPCX</a>');
    expect(out).toContain('<time dateTime="2027-01-27">Jan 27, 2027</time>');
    expect(out).not.toMatch(/SEC deadline:|Next SEC deadline|watch-flag/);
  });

  it("before migration 0010 (no tables): the same, not an error", async () => {
    const out = await render("en", `${EARNINGS_SEED}\n${NO_TRACKED_TABLES}`);
    expect(out).toContain("No filings tracked yet.");
    expect(out).toContain('<time dateTime="2027-02-24">Feb 24, 2027</time>');
    expect(await render("zh", NO_TRACKED_TABLES)).toContain("暂无追踪到的文件。");
  });

  it("with nothing at all: no dates in the next 120 days", async () => {
    expect(await render("en", "")).toContain("No dates in the next 120 days.");
  });
});

/**
 * The page as it read during the extension (Dec 7, before the 10-Q came in), with a report past its deadline and
 * an older late 10-K with an unread notice: every late-state sentence in both languages.
 */
describe("the watchlist page while a report is late", () => {
  beforeEach(() => at("2026-12-07T17:00:00Z"));

  const LATE = `${SEED}
    DELETE FROM tracked_filings WHERE accepted_at > '2026-12-07';
    UPDATE tracked_deadlines SET filed_accession = NULL, filed_date = NULL WHERE ticker = 'NVDA' AND form = '10-Q';
    INSERT INTO tracked_deadlines (ticker, form, period_end, due_date, rule_days, filer, updated_at)
      VALUES ('SPCX','10-Q','2026-09-30','2026-11-16',45,'other','2026-12-07T15:00:00Z');
    INSERT INTO tracked_filings (accession, ticker, cik, form, items, filing_date, accepted_at, period, index_url, read_state, first_seen_at) VALUES
      ('0001318605-25-000020','TSLA',1318605,'10-K','','2025-03-20','2025-03-20T20:05:00Z','2024-12-31','https://www.sec.gov/t20','none','2025-03-20T20:10:00Z'),
      ('0001318605-25-000012','TSLA',1318605,'NT 10-K','','2025-03-04','2025-03-04T21:00:00Z','2025-03-04','https://www.sec.gov/t12','read','2025-03-04T21:10:00Z');
    INSERT INTO tracked_notices (accession, ticker, late_form, period_end, seeks_extension, change_expected, reason, reason_cut)
      VALUES ('0001318605-25-000012','TSLA','10-K',NULL,0,NULL,NULL,0);
    INSERT INTO tracked_deadlines (ticker, form, period_end, due_date, rule_days, filer, notice_accession, filed_accession, filed_date, updated_at)
      VALUES ('TSLA','10-K','2024-12-31','2025-03-03',60,'large','0001318605-25-000012','0001318605-25-000020','2025-03-20','2025-03-20T20:10:00Z');`;

  const render = async (locale: "en" | "zh") => {
    env.db = memoryD1(LATE);
    return renderToStaticMarkup(await WatchlistPage(props(locale)));
  };

  it("says a late notice was filed when the report is overdue with no extension, in both languages", async () => {
    // The notice gave no extension (its box was not checked, or it came too late): the report is overdue, and
    // the company's line still says a notice was filed.
    env.db = memoryD1(`${SEED}
      DELETE FROM tracked_filings WHERE accepted_at > '2026-12-07';
      UPDATE tracked_deadlines SET filed_accession = NULL, filed_date = NULL, extended_due = NULL WHERE ticker = 'NVDA' AND form = '10-Q';`);
    expect(renderToStaticMarkup(await WatchlistPage(props("en")))).toContain(
      '<p class="watch-flag">Quarterly report (10-Q) for the period ended Oct 25, 2026 is past its Dec 4, 2026 deadline and not on file; the company filed a late-filing notice on Dec 4, 2026.</p>',
    );
    expect(renderToStaticMarkup(await WatchlistPage(props("zh")))).toContain(
      '<p class="watch-flag">季度报告（10-Q）（报告期截至2026年10月25日）已过2026年12月4日的截止日，尚未提交；公司已于2026年12月4日提交延期提交通知。</p>',
    );
  });

  it("flags a notice by itself when no report row is tied to it, in both languages", async () => {
    // An unread notice (no period) covers no deadline row, so the flag cannot say the report followed.
    env.db = memoryD1(`${SEED}
      UPDATE tracked_deadlines SET extended_due = NULL, notice_accession = NULL WHERE ticker = 'NVDA' AND form = '10-Q';`);
    at("2026-12-11T17:00:00Z");
    expect(renderToStaticMarkup(await WatchlistPage(props("en")))).toContain(
      '<p class="watch-flag">Filed a late-filing notice (NT 10-Q) on Dec 4, 2026.</p>',
    );
    expect(renderToStaticMarkup(await WatchlistPage(props("zh")))).toContain(
      '<p class="watch-flag">2026年12月4日提交了延期提交通知（NT 10-Q）。</p>',
    );
    env.db = memoryD1(SEED);
    expect(renderToStaticMarkup(await WatchlistPage(props("zh")))).toContain(
      '<p class="watch-flag">2026年12月4日提交了延期提交通知（NT 10-Q）；报告已于2026年12月9日提交。</p>',
    );
  });

  it("in English", async () => {
    const out = await render("en");
    expect(out).toContain(
      '<p class="watch-flag">Quarterly report (10-Q) for the period ended Oct 25, 2026 is past its Dec 4, 2026 deadline; the company says it will file by Dec 9, 2026.</p>',
    );
    expect(out).toContain("Next SEC deadline: Quarterly report (10-Q), due Dec 9, 2026 (extended)");
    expect(out).toContain(
      '<time dateTime="2026-12-09">Dec 9, 2026</time> <a class="more" href="/en/t/NVDA">NVDA</a></span><span class="date-end"><span>SEC deadline, extended by a late-filing notice: Quarterly report (10-Q), period ended Oct 25, 2026</span>',
    );
    expect(out).toContain(
      '<p class="watch-flag">Quarterly report (10-Q) for the period ended Sep 30, 2026 is past its Nov 16, 2026 deadline and not on file.</p>',
    );
    expect(out).toContain("Says it will file by Dec 9, 2026.");
    // A late 10-K from another year: the year in its time, and the missed deadline; its notice unread but its form.
    expect(out).toContain('<time dateTime="2025-03-20T20:05:00Z">Mar 20, 2025, 4:05 PM ET</time>');
    expect(out).toContain("Period ended Dec 31, 2024. Filed Mar 20, after the Mar 3 deadline.");
    expect(out).toContain('<p class="watch-detail">Late report: Annual report (10-K).</p>');
    expect(out).not.toMatch(/\{(form|date|due|period|extended|filed)\}/);
  });

  it("in Chinese", async () => {
    const out = await render("zh");
    expect(out).toContain("季度报告（10-Q）（报告期截至2026年10月25日）已过2026年12月4日的截止日；公司称最迟于2026年12月9日提交。");
    expect(out).toContain("下一个 SEC 截止日：季度报告（10-Q），截止日2026年12月9日（已延期）");
    expect(out).toContain("SEC 截止日，因延期提交通知而延后：季度报告（10-Q），报告期截至2026年10月25日");
    expect(out).toContain("季度报告（10-Q）（报告期截至2026年9月30日）已过2026年11月16日的截止日，尚未提交。");
    expect(out).toContain("2025年3月20日 下午4:05（美东）");
    expect(out).toContain("报告期截至2024年12月31日。3月20日提交，晚于3月3日的截止日。");
    expect(out).toContain("延期的报告：年度报告（10-K）。");
    expect(out).not.toMatch(/\{(form|date|due|period|extended|filed)\}/);
  });
});
