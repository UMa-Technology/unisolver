//! Star-pattern matching for unisolver's narrow-field engine: a star-centred blind pattern
//! index ([`blind`]), hinted triangle matching ([`solve`]), packed star tiles ([`catalog`])
//! and the TAN/SIP [`Wcs`].
//!
//! Derived from seiza v0.19.2 (<https://github.com/theatrus/seiza>), Copyright Yann Ramin,
//! licensed under the Apache License 2.0 (see `LICENSE`). Changes for unisolver: only the
//! modules above are kept (no star detection, object catalogs or data paths), and solves take
//! optional deadlines (`solve_until`, `solve_blind_until`, [`Error::Timeout`]) that the blind
//! search also checks while it enumerates patterns. Later upstream solver changes ported by hand
//! (seiza pull requests): the search-wide false-match probability (#275, with the hinted limit a
//! [`solve::SolveHint`] field), stopping a blind batch at its first verified hypothesis (#317),
//! the refit against every catalog star (#321), verifying blind fields from their quad's
//! solution (#323, kept only when the refit is under a pixel), ending the blind search early on
//! a standout field (#326), binary-search matching (#327) and the hinted search's windows and
//! inlier counts in parallel (#318); none changes the file formats or the index bytes. File formats: blind indexes
//! ([`blind::INDEX_MAGIC`], `UNIBLIX1`) and star tiles ([`catalog::TILE_MAGIC`], `UNISTAR1`),
//! seiza's layouts under unisolver's own headers.

pub mod blind;
mod cancel;
pub mod catalog;
pub mod detect;
pub mod solve;
pub mod wcs;

pub use cancel::CancelSignal;
pub use detect::DetectedStar;
pub use solve::SolveLimits;
pub use wcs::{FitsCardValue, Sip, Wcs, image_center};

/// What [`blind::BlindIndex::build`] writes: the same inputs give the same bytes for the same
/// value (here seiza 0.19.2's builder output with unisolver's index header). Package reports
/// record it; change it, and the hash in `tests/golden.rs`, whenever a change alters the bytes.
pub const INDEX_BUILDER: &str = "starmatch-1";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("catalog error: {0}")]
    Catalog(String),
    #[error("solve failed: {0}")]
    Solve(String),
    #[error("solve timed out")]
    Timeout,
    /// The caller asked a solve to stop through a [`CancelSignal`].
    #[error("cancelled by the caller")]
    Cancelled,
}
