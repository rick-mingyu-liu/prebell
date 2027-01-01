//! Watchlist report comparison: what changed in a 10-Q's or 10-K's text
//! against the previous report. Code finds the changed passages
//! (`text`, `diff`); a writer and a judge say what they state (`write`,
//! `check`, `judge`, `step`). Shadow only, switched off by default. Design:
//! `docs/superpowers/specs/2026-12-29-watchlist-comparison-design.md`.

pub mod brief;
pub mod check;
pub mod diff;
pub mod judge;
pub mod read;
pub mod step;
pub mod text;
pub mod write;
