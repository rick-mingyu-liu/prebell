//! The folder of real reports: its `manifest.json`, and `fetch`, which adds
//! to it from EDGAR.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::NaiveDate;
use prebell_core::ipo::check::doc_url;
use prebell_core::providers::ProviderError;
use prebell_core::track::check::{parse_submissions, Submission, TrackFilings};
use prebell_core::track::compare::read::{ReportDocs, ReportRow, TEXT_MAX_BYTES};
use prebell_core::track::fiscal::Report;
use prebell_core::track::summary::company_name;
use prebell_core::track::Tracked;
use serde::{Deserialize, Serialize};

use crate::http::prefix;

/// One report of the folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub ticker: String,
    pub company: String,
    pub accession: String,
    pub form: String,
    /// YYYY-MM-DD, as `filed`.
    pub period: String,
    pub filed: String,
    pub url: String,
    /// Its name in the folder.
    pub file: String,
}

impl Entry {
    fn new(t: &Tracked, s: &Submission, period: &str) -> Entry {
        Entry {
            ticker: t.ticker.clone(),
            company: company_name(&t.ticker),
            accession: s.accession.clone(),
            form: s.form.clone(),
            period: period.to_string(),
            filed: s.filing_date.clone(),
            url: doc_url(t.cik, &s.accession, &s.primary_doc),
            file: format!("{}-{}-{period}.htm", t.ticker, s.form),
        }
    }

    /// The row the Worker would hold for it.
    pub fn row(&self) -> ReportRow {
        ReportRow {
            accession: self.accession.clone(),
            ticker: self.ticker.clone(),
            form: self.form.clone(),
            filing_date: self.filed.clone(),
            accepted_at: format!("{}T21:00:00Z", self.filed),
            period: Some(self.period.clone()),
            doc_url: Some(self.url.clone()),
            ..Default::default()
        }
    }
}

fn manifest_path(dir: &Path) -> PathBuf {
    dir.join("manifest.json")
}

/// The folder's manifest; empty when it has none yet.
pub fn load(dir: &Path) -> Result<Vec<Entry>, String> {
    let path = manifest_path(dir);
    if !path.exists() {
        return Ok(vec![]);
    }
    let raw = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("{}: {e}", path.display()))
}

/// Writes a file whole or not at all: a stopped run leaves no half document
/// that a later one would take for a whole one.
fn write(path: &Path, body: &str) -> Result<(), String> {
    let part = path.with_extension("part");
    fs::write(&part, body)
        .and_then(|()| fs::rename(&part, path))
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn save(dir: &Path, entries: &mut [Entry]) -> Result<(), String> {
    entries.sort_by(|a, b| (&a.ticker, &b.period).cmp(&(&b.ticker, &a.period)));
    let json = serde_json::to_string_pretty(entries).map_err(|e| e.to_string())?;
    write(&manifest_path(dir), &(json + "\n"))
}

/// EDGAR as `fetch` reads it.
pub trait Sec: TrackFilings + ReportDocs {}
impl<T: TrackFilings + ReportDocs> Sec for T {}

/// Where `fetch` reads each company's filing list.
pub enum Source<'a> {
    /// EDGAR, which also serves the documents.
    Edgar(&'a dyn Sec),
    /// Saved submissions, `sub-<CIK, 10 digits>.json`: no request is made,
    /// and only documents already in the folder get their entry.
    Saved(&'a Path),
}

/// What one `fetch` did, as file names.
#[derive(Debug, Default, PartialEq)]
pub struct Fetched {
    pub downloaded: Vec<String>,
    /// Already in the folder with no entry; it has one now.
    pub adopted: Vec<String>,
    /// Already in the folder and in the manifest.
    pub skipped: usize,
    /// Not in the folder and not asked for (saved submissions only).
    pub absent: Vec<String>,
    /// What went wrong, without stopping the run.
    pub failed: Vec<String>,
}

/// EDGAR refusing requests: the run stops at once.
fn is_refusal(e: &ProviderError) -> bool {
    matches!(e, ProviderError::Http(403 | 429))
}

fn stopped(what: &str, e: &ProviderError) -> String {
    format!("EDGAR refused the request for {what} ({e}); stopped, what was downloaded is kept")
}

/// Every 10-Q and 10-K the companies filed on `since` or later, one request
/// at a time. The manifest is written after each document.
pub async fn fetch(
    dir: &Path,
    companies: &[&Tracked],
    since: NaiveDate,
    source: Source<'_>,
) -> Result<Fetched, String> {
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut entries = load(dir)?;
    let mut out = Fetched::default();
    for t in companies {
        let company = match &source {
            Source::Edgar(sec) => sec.submissions(t.cik).await,
            Source::Saved(from) => {
                let path = from.join(format!("sub-{:010}.json", t.cik));
                let json =
                    fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                parse_submissions(&json)
            }
        };
        let company = match company {
            Ok(c) => c,
            Err(e) if is_refusal(&e) => {
                return Err(stopped(&format!("{}'s filing list", t.ticker), &e))
            }
            Err(e) => {
                out.failed.push(format!("{}'s filing list: {e}", t.ticker));
                continue;
            }
        };
        let since = since.to_string();
        let reports = company
            .filings
            .iter()
            .filter(|s| Report::of_form(&s.form).is_some() && s.filing_date >= since);
        for s in reports {
            let Some(period) = s.period.as_deref().filter(|_| !s.primary_doc.is_empty()) else {
                out.failed.push(format!(
                    "{} {}: EDGAR's list has no period or no document for it",
                    t.ticker, s.accession
                ));
                continue;
            };
            let entry = Entry::new(t, s, period);
            if entries
                .iter()
                .any(|e| e.file == entry.file && e.accession != entry.accession)
            {
                out.failed.push(format!(
                    "{}: another report for the same period has this name; {} left out",
                    entry.file, entry.accession
                ));
                continue;
            }
            let path = dir.join(&entry.file);
            let is_listed = entries.iter().any(|e| e.accession == entry.accession);
            if path.exists() {
                if is_listed {
                    out.skipped += 1;
                    continue;
                }
                out.adopted.push(entry.file.clone());
            } else {
                let Source::Edgar(sec) = &source else {
                    out.absent.push(entry.file);
                    continue;
                };
                match sec.report_html(&entry.url).await {
                    Ok((html, _)) if html.to_ascii_lowercase().contains("<html") => {
                        write(&path, &html)?;
                        out.downloaded.push(entry.file.clone());
                    }
                    Ok(_) => {
                        out.failed
                            .push(format!("{}: what came is not HTML; not kept", entry.file));
                        continue;
                    }
                    Err(e) if is_refusal(&e) => return Err(stopped(&entry.file, &e)),
                    Err(e) => {
                        out.failed.push(format!("{}: {e}", entry.file));
                        continue;
                    }
                }
            }
            entries.retain(|e| e.accession != entry.accession);
            entries.push(entry);
            save(dir, &mut entries)?;
        }
    }
    Ok(out)
}

/// The reports with the accessions `only`, or all when it is empty.
pub fn wanted<'a>(entries: &'a [Entry], only: &[String]) -> Result<Vec<&'a Entry>, String> {
    if let Some(a) = only
        .iter()
        .find(|a| !entries.iter().any(|e| e.accession == **a))
    {
        return Err(format!("{a} is not in the manifest"));
    }
    let is_wanted = |e: &&Entry| only.is_empty() || only.contains(&e.accession);
    Ok(entries.iter().filter(is_wanted).collect())
}

/// The folder's documents in place of EDGAR.
pub struct DirDocs {
    files: HashMap<String, PathBuf>,
}

impl DirDocs {
    /// `Err` names a listed document that is not in the folder.
    pub fn new(dir: &Path, entries: &[Entry]) -> Result<DirDocs, String> {
        let mut files = HashMap::new();
        for e in entries {
            let path = dir.join(&e.file);
            if !path.is_file() {
                return Err(format!(
                    "{} is in the manifest and not in the folder",
                    path.display()
                ));
            }
            files.insert(e.url.clone(), path);
        }
        Ok(DirDocs { files })
    }
}

#[async_trait(?Send)]
impl ReportDocs for DirDocs {
    async fn report_html(&self, url: &str) -> Result<(String, bool), ProviderError> {
        let path = self.files.get(url).ok_or(ProviderError::Http(404))?;
        let body = fs::read(path).map_err(|e| ProviderError::Network(e.to_string()))?;
        let html = prefix(&body, TEXT_MAX_BYTES);
        // As the core's EDGAR client says it.
        let cut = html.len() + 4 > TEXT_MAX_BYTES;
        Ok((html, cut))
    }
}

#[cfg(test)]
pub(crate) mod tests;
