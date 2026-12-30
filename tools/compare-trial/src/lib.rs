//! The offline trial for watchlist report comparisons (design section 10,
//! `docs/superpowers/specs/2026-12-29-watchlist-comparison-design.md`): the
//! production code of `prebell_core::track::compare` over real reports kept
//! in a folder outside the repository.

pub mod brief;
pub mod docs;
pub mod http;
pub mod report;
pub mod run;
