//! When a tracked company's quarterly and annual reports are due: the period
//! ends from its fiscal calendar, and the SEC's rule for each.
//!
//! - Form 10-Q, General Instruction A.1: 40 days after the fiscal quarter for
//!   large accelerated and accelerated filers, 45 for all other registrants.
//! - Form 10-K, General Instruction A.(2): 60 days after the fiscal year for
//!   large accelerated filers, 75 for accelerated filers, 90 for all others.
//! - Exchange Act Rule 0-3: a due date on a Saturday, Sunday or holiday moves
//!   to the next business day.
//! - Form 12b-25, Part II (b), and the staff's Exchange Act Rules
//!   interpretations 135.03 and 135.04: with a late-filing notice the report
//!   is due 5 (10-Q) or 15 (10-K) calendar days after that due date, and an
//!   extension that ends on a Saturday, Sunday or holiday moves the same way.
//!
//! A rule, never a company's own announcement: the page says so.

use chrono::{Datelike, Duration, NaiveDate, Weekday};

use super::{Filer, Fiscal};

/// The periodic report a period end calls for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Report {
    Quarterly,
    Annual,
}

impl Report {
    /// The EDGAR form code.
    pub fn form(self) -> &'static str {
        match self {
            Report::Quarterly => "10-Q",
            Report::Annual => "10-K",
        }
    }

    /// `10-Q` and `10-K` only: an amendment or a transition report has no
    /// deadline row.
    pub fn of_form(form: &str) -> Option<Report> {
        match form {
            "10-Q" => Some(Report::Quarterly),
            "10-K" => Some(Report::Annual),
            _ => None,
        }
    }

    /// The report a form belongs to, counting its amendments and the
    /// transition reports (`10-Q/A`, `10-KT`): they have no deadline row of
    /// their own, but one on file means that period is not missing.
    pub fn family(form: &str) -> Option<Report> {
        if form.starts_with("10-Q") {
            Some(Report::Quarterly)
        } else if form.starts_with("10-K") {
            Some(Report::Annual)
        } else {
            None
        }
    }
}

fn ymd(y: i32, m: u32, d: u32) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(y, m, d)
}

/// The last day of month `m` of year `y`.
fn month_end(y: i32, m: u32) -> Option<NaiveDate> {
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    ymd(ny, nm, 1).map(|d| d - Duration::days(1))
}

/// The last `wd` of month `m` of year `y`.
fn last_weekday(y: i32, m: u32, wd: Weekday) -> Option<NaiveDate> {
    let end = month_end(y, m)?;
    let back = (7 + end.weekday().num_days_from_monday() - wd.num_days_from_monday()) % 7;
    Some(end - Duration::days(back as i64))
}

/// The `n`th `wd` of month `m` of year `y` (`n` from 1).
fn nth_weekday(y: i32, m: u32, wd: Weekday, n: u32) -> Option<NaiveDate> {
    let first = ymd(y, m, 1)?;
    let ahead = (7 + wd.num_days_from_monday() - first.weekday().num_days_from_monday()) % 7;
    Some(first + Duration::days((ahead + 7 * (n - 1)) as i64))
}

/// A holiday on a Saturday is observed the Friday before, one on a Sunday
/// the Monday after.
fn observed(d: NaiveDate) -> NaiveDate {
    match d.weekday() {
        Weekday::Sat => d - Duration::days(1),
        Weekday::Sun => d + Duration::days(1),
        _ => d,
    }
}

/// The federal holidays observed in calendar year `y` (5 U.S.C. 6103), by
/// their rules. New Year's Day of `y + 1` is included when it is observed
/// on December 31 of `y`.
fn federal_holidays(y: i32) -> Vec<NaiveDate> {
    let fixed = |m, d| ymd(y, m, d).map(observed);
    let mut out: Vec<NaiveDate> = [
        fixed(1, 1),
        nth_weekday(y, 1, Weekday::Mon, 3),
        nth_weekday(y, 2, Weekday::Mon, 3),
        last_weekday(y, 5, Weekday::Mon),
        // Juneteenth, a federal holiday since 2021.
        fixed(6, 19).filter(|_| y >= 2021),
        fixed(7, 4),
        nth_weekday(y, 9, Weekday::Mon, 1),
        nth_weekday(y, 10, Weekday::Mon, 2),
        fixed(11, 11),
        nth_weekday(y, 11, Weekday::Thu, 4),
        fixed(12, 25),
    ]
    .into_iter()
    .flatten()
    .collect();
    if let Some(next) = ymd(y + 1, 1, 1).map(observed).filter(|d| d.year() == y) {
        out.push(next);
    }
    out
}

/// A day the SEC takes filings: not a Saturday, a Sunday or a federal holiday.
pub fn business_day(d: NaiveDate) -> bool {
    !matches!(d.weekday(), Weekday::Sat | Weekday::Sun) && !federal_holidays(d.year()).contains(&d)
}

/// `d`, or the first business day after it.
pub fn business_day_on_or_after(d: NaiveDate) -> NaiveDate {
    let mut n = d;
    while !business_day(n) {
        n += Duration::days(1);
    }
    n
}

/// The fiscal year end that falls in calendar year `y`.
fn year_end(fiscal: Fiscal, y: i32) -> Option<NaiveDate> {
    match fiscal {
        Fiscal::MonthEnd(m) => month_end(y, m),
        Fiscal::LastSunday(m) => last_weekday(y, m, Weekday::Sun),
    }
}

/// Every period end in `from..=to`, oldest first, with the report it calls
/// for: the fiscal year end (10-K) and the three quarter ends before it
/// (10-Q). A month-end year has its quarters on calendar month ends; a
/// 52/53-week year has them 13, 26 and 39 weeks after the previous year end.
pub fn period_ends(fiscal: Fiscal, from: NaiveDate, to: NaiveDate) -> Vec<(NaiveDate, Report)> {
    let mut out: Vec<(NaiveDate, Report)> = Vec::new();
    for y in (from.year() - 1)..=(to.year() + 1) {
        let Some(end) = year_end(fiscal, y) else {
            continue;
        };
        out.push((end, Report::Annual));
        for q in 1..=3u32 {
            let quarter = match fiscal {
                Fiscal::MonthEnd(m) => {
                    // 3, 6 and 9 months after the year end.
                    let months = m + 3 * q;
                    let (qy, qm) = if months > 12 {
                        (y + 1, months - 12)
                    } else {
                        (y, months)
                    };
                    month_end(qy, qm)
                }
                Fiscal::LastSunday(_) => Some(end + Duration::weeks(13 * q as i64)),
            };
            if let Some(d) = quarter {
                out.push((d, Report::Quarterly));
            }
        }
    }
    out.retain(|(d, _)| *d >= from && *d <= to);
    out.sort();
    out.dedup();
    out
}

/// Days after the period end the form's instructions allow.
pub fn rule_days(report: Report, filer: Filer) -> i64 {
    match (report, filer) {
        (Report::Quarterly, Filer::Large | Filer::Accelerated) => 40,
        (Report::Quarterly, Filer::Other) => 45,
        (Report::Annual, Filer::Large) => 60,
        (Report::Annual, Filer::Accelerated) => 75,
        (Report::Annual, Filer::Other) => 90,
    }
}

/// The last day the report is on time.
pub fn due_date(period_end: NaiveDate, report: Report, filer: Filer) -> NaiveDate {
    business_day_on_or_after(period_end + Duration::days(rule_days(report, filer)))
}

/// The last day the report is on time after a late-filing notice whose
/// Part II box is checked, from `due` (`due_date`).
pub fn extended_due(due: NaiveDate, report: Report) -> NaiveDate {
    let days = match report {
        Report::Quarterly => 5,
        Report::Annual => 15,
    };
    business_day_on_or_after(due + Duration::days(days))
}

/// The last day a late-filing notice for a report due on `due` can be filed
/// and still give the extension: one business day after the due date (Rule
/// 12b-25(a)).
pub fn notice_deadline(due: NaiveDate) -> NaiveDate {
    business_day_on_or_after(due + Duration::days(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::track::{parse_list, Tracked};

    const HISTORY: &str = include_str!("../../tests/fixtures/edgar_track_report_history.tsv");
    const LIST: &str = include_str!("../../data/tracked.tsv");

    fn d(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    /// `(ticker, report, period end, filing date)` for every 10-Q and 10-K
    /// the four companies have on EDGAR.
    fn history() -> Vec<(String, Report, NaiveDate, NaiveDate)> {
        HISTORY
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .map(|l| {
                let c: Vec<&str> = l.split('\t').collect();
                (
                    c[0].to_string(),
                    Report::of_form(c[1]).unwrap(),
                    d(c[2]),
                    d(c[3]),
                )
            })
            .collect()
    }

    fn company(ticker: &str) -> Tracked {
        parse_list(LIST)
            .unwrap()
            .into_iter()
            .find(|t| t.ticker == ticker)
            .unwrap()
    }

    #[test]
    fn federal_holidays_follow_their_rules() {
        for day in [
            "2026-01-01", // New Year's Day
            "2026-01-19", // Martin Luther King Jr. Day
            "2026-02-16", // Washington's Birthday
            "2026-05-25", // Memorial Day
            "2026-06-19", // Juneteenth
            "2026-07-03", // Independence Day, a Saturday in 2026
            "2026-09-07", // Labor Day
            "2026-10-12", // Columbus Day
            "2026-11-11", // Veterans Day
            "2026-11-26", // Thanksgiving
            "2026-12-25", // Christmas
            "2027-12-31", // New Year's Day 2028, a Saturday
            "2023-01-02", // New Year's Day 2023, a Sunday
        ] {
            assert!(!business_day(d(day)), "{day}");
        }
        // NYSE closes on Good Friday; the SEC does not. The day after
        // Thanksgiving and a plain Monday are business days too.
        for day in ["2026-04-03", "2026-11-27", "2026-12-07", "2026-07-06"] {
            assert!(business_day(d(day)), "{day}");
        }
        // Juneteenth before it was a federal holiday.
        assert!(business_day(d("2020-06-19")));
        assert_eq!(business_day_on_or_after(d("2026-07-03")), d("2026-07-06"));
        assert_eq!(business_day_on_or_after(d("2026-12-09")), d("2026-12-09"));
    }

    #[test]
    fn every_reported_period_is_one_the_fiscal_rule_gives() {
        let rows = history();
        assert_eq!(rows.len(), 70);
        for (ticker, report, period, _) in &rows {
            let t = company(ticker);
            let ends = period_ends(t.fiscal, *period, *period);
            assert_eq!(ends, vec![(*period, *report)], "{ticker} {period}");
        }
    }

    #[test]
    fn the_rule_gives_no_period_a_company_did_not_report() {
        // Between a company's first and last report here, the rule's periods
        // are exactly the reported ones (no extra quarter, none missing).
        let rows = history();
        for ticker in ["NVDA", "TSLA", "META", "SPCX"] {
            let mine: Vec<(NaiveDate, Report)> = {
                let mut v: Vec<_> = rows
                    .iter()
                    .filter(|r| r.0 == ticker)
                    .map(|r| (r.2, r.1))
                    .collect();
                v.sort();
                v
            };
            let (first, last) = (mine[0].0, mine[mine.len() - 1].0);
            assert_eq!(
                period_ends(company(ticker).fiscal, first, last),
                mine,
                "{ticker}"
            );
        }
    }

    #[test]
    fn every_past_report_met_its_computed_deadline_but_nvidias_late_one() {
        let mut late = Vec::new();
        for (ticker, report, period, filed) in history() {
            let due = due_date(period, report, company(&ticker).filer);
            if filed > due {
                late.push((ticker, report.form(), period, filed, due));
            }
        }
        assert_eq!(
            late,
            vec![(
                "NVDA".to_string(),
                "10-Q",
                d("2026-10-25"),
                d("2026-12-09"),
                d("2026-12-04")
            )]
        );
    }

    #[test]
    fn nvidias_late_10q_was_filed_on_the_last_day_of_the_extension() {
        let due = due_date(d("2026-10-25"), Report::Quarterly, Filer::Large);
        assert_eq!(due, d("2026-12-04"));
        assert_eq!(extended_due(due, Report::Quarterly), d("2026-12-09"));
    }

    #[test]
    fn a_due_date_on_a_weekend_or_holiday_moves_to_the_next_business_day() {
        // Tesla's 2025 10-K: 60 days after 2025-12-31 is Sunday 2026-03-01.
        assert_eq!(
            due_date(d("2025-12-31"), Report::Annual, Filer::Large),
            d("2026-03-02")
        );
        // The staff's example (interpretation 135.03): a 10-K due Sunday
        // March 31 is due Monday April 1, and with a notice Tuesday April 16.
        let due = business_day_on_or_after(d("2024-03-31"));
        assert_eq!(due, d("2024-04-01"));
        assert_eq!(extended_due(due, Report::Annual), d("2024-04-16"));
        // 135.04: an extension that ends on a Saturday runs to Monday.
        assert_eq!(
            extended_due(d("2026-11-09"), Report::Quarterly),
            d("2026-11-16")
        );
        // 45 days after 2026-09-30 is Saturday 2026-11-14.
        assert_eq!(
            due_date(d("2026-09-30"), Report::Quarterly, Filer::Other),
            d("2026-11-16")
        );
    }

    #[test]
    fn the_days_are_the_form_instructions() {
        use Filer::*;
        use Report::*;
        assert_eq!(rule_days(Quarterly, Large), 40);
        assert_eq!(rule_days(Quarterly, Accelerated), 40);
        assert_eq!(rule_days(Quarterly, Other), 45);
        assert_eq!(rule_days(Annual, Large), 60);
        assert_eq!(rule_days(Annual, Accelerated), 75);
        assert_eq!(rule_days(Annual, Other), 90);
    }

    #[test]
    fn a_late_filing_notice_has_one_business_day() {
        // Due Friday Dec 4, 2026: the notice by Monday Dec 7.
        assert_eq!(notice_deadline(d("2026-12-04")), d("2026-12-07"));
        // Due Wednesday Nov 25, 2026: Thanksgiving is skipped.
        assert_eq!(notice_deadline(d("2026-11-25")), d("2026-11-27"));
        assert_eq!(notice_deadline(d("2026-12-08")), d("2026-12-09"));
    }

    #[test]
    fn the_next_annual_reports() {
        // Nvidia's fiscal 2027 is a 53-week year ending 2027-01-31 (its 10-Q
        // for the quarter ended 2026-10-25, note 1).
        let nvda = company("NVDA");
        assert_eq!(
            period_ends(nvda.fiscal, d("2026-10-26"), d("2027-06-30")),
            vec![
                (d("2027-01-31"), Report::Annual),
                (d("2027-05-02"), Report::Quarterly)
            ]
        );
        assert_eq!(
            due_date(d("2027-01-31"), Report::Annual, nvda.filer),
            d("2027-04-01")
        );
        let tsla = company("TSLA");
        assert_eq!(
            period_ends(tsla.fiscal, d("2026-10-01"), d("2027-03-31")),
            vec![
                (d("2026-12-31"), Report::Annual),
                (d("2027-03-31"), Report::Quarterly)
            ]
        );
        assert_eq!(
            due_date(d("2026-12-31"), Report::Annual, tsla.filer),
            d("2027-03-01")
        );
        assert_eq!(
            due_date(d("2026-12-31"), Report::Annual, company("SPCX").filer),
            d("2027-03-31")
        );
    }

    #[test]
    fn a_fiscal_year_that_ends_mid_year_has_its_quarters_in_the_next_calendar_year() {
        // A September year end: quarters end December, March and June.
        assert_eq!(
            period_ends(Fiscal::MonthEnd(9), d("2026-09-30"), d("2027-09-30")),
            vec![
                (d("2026-09-30"), Report::Annual),
                (d("2026-12-31"), Report::Quarterly),
                (d("2027-03-31"), Report::Quarterly),
                (d("2027-06-30"), Report::Quarterly),
                (d("2027-09-30"), Report::Annual),
            ]
        );
    }
}
