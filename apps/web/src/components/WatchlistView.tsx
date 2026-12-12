import Link from "next/link";
import type { Locale } from "../i18n/routing";
import { todayEt } from "../lib/earnings";
import { companyLogoInfo } from "../lib/logos";
import { formatDate, formatEtTime, formatMonthDay } from "../lib/time";
import {
  AHEAD_DAYS,
  type CompanyFlag,
  type CompanySummary,
  type DateAhead,
  deadlineState,
  formLabel,
  itemLabels,
  type TrackedFiling,
  type Watchlist,
} from "../lib/tracked";
import { translator } from "../lib/translator";

type T = ReturnType<typeof translator>;

/** When EDGAR accepted a filing, as the ET day and time: "Dec 9, 4:41 PM ET", with the year when it is not this one. */
function acceptedLabel(iso: string, locale: Locale, today: string): string {
  const day = todayEt(new Date(iso));
  const date = day.slice(0, 4) === today.slice(0, 4) ? formatMonthDay(day, locale) : formatDate(day, locale);
  const time = formatEtTime(iso, locale);
  return locale === "en" ? `${date}, ${time}` : `${date} ${time}`;
}

const SEC_REL = "noopener noreferrer";

/**
 * Rick's watchlist (unlisted): the tracked companies with their next earnings date and SEC deadline, the dates
 * ahead, and the recent filings. Every EDGAR text is plain text; a notice's stated reason and an 8-K's item text
 * each sit behind a native disclosure, labelled as the company's own words, beside the link to the filing.
 */
export default function WatchlistView({ data, locale, today }: { data: Watchlist; locale: Locale; today: string }) {
  const t = translator(locale);
  return (
    <div className="list-page">
      <h1>{t("watchlist.title")}</h1>
      <p className="meta watch-intro">{t("watchlist.intro")}</p>

      <section aria-labelledby="watch-companies">
        <h2 className="section-title" id="watch-companies">
          {t("watchlist.companies")}
        </h2>
        <ul className="date-list">
          {data.companies.map((c) => (
            <Company key={c.ticker} c={c} locale={locale} t={t} />
          ))}
        </ul>
      </section>

      <section aria-labelledby="watch-ahead">
        <h2 className="section-title" id="watch-ahead">
          {t("watchlist.datesAhead")}
        </h2>
        {data.ahead.length === 0 ? (
          <p className="muted">{t("watchlist.datesAheadNone", { days: AHEAD_DAYS })}</p>
        ) : (
          <ul className="date-list">
            {data.ahead.map((a) => (
              <Ahead key={`${a.kind}:${a.ticker}:${a.date}:${a.kind === "deadline" ? a.deadline.form : ""}`} a={a} locale={locale} t={t} />
            ))}
          </ul>
        )}
      </section>

      <section aria-labelledby="watch-filings">
        <h2 className="section-title" id="watch-filings">
          {t("watchlist.recentFilings")}
        </h2>
        {data.filings.length === 0 ? (
          <p className="muted">{t("watchlist.noFilings")}</p>
        ) : (
          <ul className="date-list">
            {data.filings.map((f) => (
              <Filing key={f.accession} f={f} locale={locale} t={t} today={today} />
            ))}
          </ul>
        )}
      </section>

      <p className="legend">{t("watchlist.legend")}</p>
    </div>
  );
}

function Company({ c, locale, t }: { c: CompanySummary; locale: Locale; t: T }) {
  const logo = companyLogoInfo(c.ticker);
  const sep = locale === "zh" ? "：" : ": ";
  const r = c.nextReport;
  const d = c.nextDeadline;
  return (
    <li className="watch-co">
      <p className="watch-co-head">
        {logo && <img className="watch-logo" src={logo.src} alt="" width={logo.width} height={logo.height} decoding="async" />}
        <span className="watch-co-name">{c.name ?? c.ticker}</span>
        <Link className="more" href={`/${locale}/t/${encodeURIComponent(c.ticker)}`}>
          {c.ticker}
        </Link>
      </p>
      <p className="meta">
        {t("watchlist.nextReport")}
        {sep}
        {r ? (
          <>
            <time dateTime={r.date}>{formatDate(r.date, locale)}</time>
            {r.slot !== "unknown" && <> · {t(`earnings.${r.slot}`)}</>} ·{" "}
            <span className={r.status === "unconfirmed" ? "muted" : undefined}>{t(`earnings.${r.status}`)}</span>
          </>
        ) : (
          t("watchlist.noReport")
        )}
      </p>
      {d && (
        <p className="meta">
          {t("watchlist.nextDeadline")}
          {sep}
          {t(d.extendedDue ? "watchlist.deadlineDueExtended" : "watchlist.deadlineDue", {
            form: formLabel(d.form, locale),
            date: formatDate(d.extendedDue ?? d.dueDate, locale),
          })}
        </p>
      )}
      {c.flag && <Flag flag={c.flag} locale={locale} t={t} />}
    </li>
  );
}

function Flag({ flag, locale, t }: { flag: CompanyFlag; locale: Locale; t: T }) {
  if (flag.kind === "notice") {
    return (
      <p className="watch-flag">
        {flag.reportFiled
          ? t("watchlist.flagNoticeFiled", {
              form: flag.form,
              date: formatDate(flag.filingDate, locale),
              filed: formatDate(flag.reportFiled, locale),
            })
          : t("watchlist.flagNotice", { form: flag.form, date: formatDate(flag.filingDate, locale) })}
      </p>
    );
  }
  const d = flag.deadline;
  const values = {
    form: formLabel(d.form, locale),
    period: formatDate(d.periodEnd, locale),
    due: formatDate(d.dueDate, locale),
    extended: d.extendedDue ? formatDate(d.extendedDue, locale) : "",
  };
  if (flag.kind === "extended") return <p className="watch-flag">{t("watchlist.flagExtended", values)}</p>;
  return (
    <p className="watch-flag">
      {flag.noticeDate
        ? t("watchlist.flagOverdueNotice", { ...values, date: formatDate(flag.noticeDate, locale) })
        : t("watchlist.flagOverdue", values)}
    </p>
  );
}

function Ahead({ a, locale, t }: { a: DateAhead; locale: Locale; t: T }) {
  const sep = locale === "zh" ? "：" : ": ";
  return (
    <li className="date-row">
      <span>
        <time dateTime={a.date}>{formatDate(a.date, locale)}</time>{" "}
        <Link className="more" href={`/${locale}/t/${encodeURIComponent(a.ticker)}`}>
          {a.ticker}
        </Link>
      </span>
      <span className="date-end">
        {a.kind === "earnings" ? (
          <span>
            {t("watchlist.earningsReport")}
            {a.earnings.slot !== "unknown" && <> · {t(`earnings.${a.earnings.slot}`)}</>} ·{" "}
            <span className={a.earnings.status === "unconfirmed" ? "muted" : undefined}>
              {t(`earnings.${a.earnings.status}`)}
            </span>
          </span>
        ) : (
          <span>
            {t(a.extended ? "watchlist.secDeadlineExtended" : "watchlist.secDeadline")}
            {sep}
            {t("watchlist.reportPeriod", {
              form: formLabel(a.deadline.form, locale),
              period: formatDate(a.deadline.periodEnd, locale),
            })}
          </span>
        )}
      </span>
    </li>
  );
}

const isReport = (form: string) => /^10-[QK]/.test(form);
const isNotice = (form: string) => form === "NT 10-Q" || form === "NT 10-K";

function Filing({ f, locale, t, today }: { f: TrackedFiling; locale: Locale; t: T; today: string }) {
  const items = /^8-K/.test(f.form) ? itemLabels(f.items, locale) : [];
  const state = f.deadline ? deadlineState(f.deadline, today) : null;
  const notice = isNotice(f.form) ? f.notice : null;
  const lines: string[] = [];
  if (isReport(f.form)) {
    if (f.period) lines.push(t("watchlist.periodEnded", { date: formatDate(f.period, locale) }));
    const d = f.deadline;
    if (d && state === "filedInExtension")
      lines.push(t("watchlist.filedInExtension", { due: formatMonthDay(d.dueDate, locale), filed: formatMonthDay(d.filedDate!, locale) }));
    if (d && state === "filedLate")
      lines.push(t("watchlist.filedLate", { due: formatMonthDay(d.dueDate, locale), filed: formatMonthDay(d.filedDate!, locale) }));
  }
  if (isNotice(f.form)) {
    // The late report's period comes from the notice itself; EDGAR's report date on a notice is its filing day.
    if (notice?.lateForm) {
      const form = formLabel(notice.lateForm, locale);
      lines.push(
        notice.periodEnd
          ? t("watchlist.lateReport", { form, period: formatDate(notice.periodEnd, locale) })
          : t("watchlist.lateReportNoPeriod", { form }),
      );
    }
    if (f.deadline?.extendedDue) lines.push(t("watchlist.willFileBy", { date: formatDate(f.deadline.extendedDue, locale) }));
    if (notice?.changeExpected) lines.push(t("watchlist.changeExpected"));
  }
  const filing = f.indexUrl && (
    <a className="more" href={f.indexUrl} rel={SEC_REL}>
      {t("watchlist.secFiling")} ↗
    </a>
  );
  return (
    <li className="watch-filing">
      <p className="meta">
        <time dateTime={f.acceptedAt}>{acceptedLabel(f.acceptedAt, locale, today)}</time> ·{" "}
        <Link href={`/${locale}/t/${encodeURIComponent(f.ticker)}`}>{f.ticker}</Link>
      </p>
      <p className="watch-form">
        {formLabel(f.form, locale)}
        {items.length > 0 && `${locale === "zh" ? "：" : ": "}${items.join(locale === "zh" ? "；" : "; ")}`}
      </p>
      {lines.length > 0 && <p className="watch-detail">{lines.join(locale === "zh" ? "" : " ")}</p>}
      {notice?.reason && (
        <details className="ipo-src-quote">
          <summary>{t("watchlist.reasonSummary")}</summary>
          <p className="meta">
            {t("watchlist.reasonQuoted")} {filing}
          </p>
          <blockquote className="ipo-quote watch-reason">{notice.reason}</blockquote>
          {notice.reasonCut && <p className="meta">{t("watchlist.reasonCut")}</p>}
        </details>
      )}
      {f.text && (
        <details className="ipo-src-quote">
          <summary>{t("watchlist.bodySummary")}</summary>
          <p className="meta">
            {t("watchlist.reasonQuoted")} {filing}
          </p>
          <blockquote className="ipo-quote watch-reason">{f.text.body}</blockquote>
          {f.text.cut && <p className="meta">{t("watchlist.reasonCut")}</p>}
        </details>
      )}
      {(f.postSlug || filing) && (
        <p className="watch-links">
          {f.postSlug && (
            <Link className="more" href={`/${locale}/p/${f.postSlug}`}>
              {t("watchlist.readCheck")} →
            </Link>
          )}
          {filing}
        </p>
      )}
    </li>
  );
}
