//! Star cores: the extraction of last resort for narrow fields.
//!
//! Stacked and stretched deep-sky frames (a smart telescope's previews, processed JPEGs) carry
//! light the regular thresholds (σ10, σ5) were not set for. Nebulosity passes them as a field of
//! blobs that swallow the stars lying on them and outweigh the rest, so none of the brightest
//! detections is a star. The halos of bright stars pass them too: each star's blob swells until
//! it takes in its neighbours, and its centroid moves by pixels. Under a higher threshold only
//! the stars' cores are left.
//!
//! No single threshold serves every frame. The noise the thresholds are measured in runs from
//! 0.5 levels (of 255) on a denoised preview to 8 on a live stack, and the band of thresholds a
//! frame solves under moves with it (σ20–100 on one frame, σ500–1400 on another); on the frames
//! measured it is a factor of three wide or more. So the fallback doubles the threshold from σ45
//! ([`SIGMAS`]) until a list solves or too few detections are left, with a short search on each
//! list.
//!
//! It runs after every other step has failed, on fields below 10° only (wider ones have the
//! spread centroids and the sky mask), never for tracking or a custom extraction, and
//! `SolveOptions::retry_alternate_profile` switches it off together with the profile retry.
use crate::error::Result;
use crate::frame::Frame;
use crate::outcome::{SolveOutcome, SolveStatus};
use crate::solver::{extract_frame, Extraction, ExtractionOptions, SolveOptions};
use rayon::prelude::*;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The thresholds tried, in order. Doubling does not step over a frame's band, and the last
/// one is above the saturated cores of a denoised 8-bit frame.
pub(crate) const SIGMAS: [f32; 6] = [45.0, 90.0, 180.0, 360.0, 720.0, 1440.0];

/// Centroids that form patterns in each attempt. With the stars' cores first in the list, 20
/// solve the frames 24 solve, in half the time.
pub(crate) const PATTERN_STARS: u32 = 20;

/// Pattern tolerance of each attempt, twice the databases' own: stacking crops, rotates and
/// warps a frame, and its stars then sit a pixel or two off any pinhole projection.
pub(crate) const MATCH_MAX_ERROR: f32 = 0.002;

/// A lost-in-space solve needs five centroids: four form the pattern and one more verifies it
const MIN_CENTROIDS: usize = 5;

/// Whether a failed solve with `opts` at a horizontal FOV of `fov_deg` takes the fallback:
/// retries switched on (`SolveOptions::retry_alternate_profile`), a profile that has one (a
/// custom extraction is the caller's own choice), blind (no tracking hint) and narrow (below
/// [`crate::spread::MIN_FOV_DEG`])
pub(crate) fn wanted(opts: &SolveOptions, fov_deg: f32) -> bool {
    opts.retry_alternate_profile
        && opts.extraction.alternate().is_some()
        && opts.attitude_hint.is_none()
        && fov_deg < crate::spread::MIN_FOV_DEG
}

/// Extracts `frame` at each threshold of [`SIGMAS`] in turn and hands the extraction to
/// `attempt`, until `attempt` returns true (it solved) or a threshold leaves too few centroids
/// to solve from (the higher ones leave fewer still). Returns the extractions made.
pub(crate) fn search(
    frame: &Frame,
    opts: &SolveOptions,
    rayon_pool: &rayon::ThreadPool,
    mut attempt: impl FnMut(&Extraction) -> Result<bool>,
) -> Result<usize> {
    let (ExtractionOptions::Ccl { max_centroids, .. }
    | ExtractionOptions::Fast { max_centroids, .. }) = opts.extraction.resolve();
    let mut extractions = 0;
    for sigma_threshold in SIGMAS {
        let cores = extract_frame(
            frame,
            &ExtractionOptions::Ccl {
                sigma_threshold,
                max_centroids,
            },
            rayon_pool,
        )?;
        extractions += 1;
        if cores.brightest.centroids.len() < MIN_CENTROIDS || attempt(&cores)? {
            break;
        }
    }
    Ok(extractions)
}

/// One threshold's attempts, `attempt` on each of `steps`, spread over the threads of
/// `rayon_pool`: they share the extraction and nothing else, and one after another they are
/// nearly all of the time the fallback adds to a frame that fails. Returns what trying them in
/// order returns, the outcomes up to and including the first that solved: a solve cancels only
/// the steps after it, so which step wins does not depend on the threads.
pub(crate) fn attempt_all<S: Sync>(
    steps: &[S],
    rayon_pool: &rayon::ThreadPool,
    attempt: impl Fn(&S) -> Result<SolveOutcome> + Sync,
) -> Result<Vec<SolveOutcome>> {
    let solved = |o: &SolveOutcome| matches!(o.status, SolveStatus::Ok);
    let first_solved = AtomicUsize::new(usize::MAX);
    let tried: Vec<Option<Result<SolveOutcome>>> = rayon_pool.install(|| {
        steps
            .par_iter()
            .enumerate()
            .with_max_len(1)
            .map(|(i, step)| {
                if i > first_solved.load(Ordering::Relaxed) {
                    return None;
                }
                let out = attempt(step);
                if out.as_ref().is_ok_and(solved) {
                    first_solved.fetch_min(i, Ordering::Relaxed);
                }
                Some(out)
            })
            .collect()
    });
    let mut outcomes = Vec::with_capacity(steps.len());
    // Only steps after a solve are missing, and the loop ends at the first solve
    for out in tried.into_iter().flatten() {
        let out = out?;
        let done = solved(&out);
        outcomes.push(out);
        if done {
            break;
        }
    }
    Ok(outcomes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outcome::Timing;
    use crate::solver::ExtractionProfile;

    #[test]
    fn narrow_blind_solves_of_a_profile_take_it() {
        let o = SolveOptions::new(2.0);
        assert!(wanted(&o, 2.0) && wanted(&o, 9.9));
        let mut clean = o.clone();
        clean.extraction = ExtractionProfile::CleanSensor;
        assert!(wanted(&clean, 2.0));
    }

    #[test]
    fn wide_fields_tracking_and_custom_extraction_never_take_it() {
        let o = SolveOptions::new(2.0);
        assert!(!wanted(&o, crate::spread::MIN_FOV_DEG) && !wanted(&o, 60.0));

        let mut tracking = o.clone();
        tracking.attitude_hint = Some([1.0, 0.0, 0.0, 0.0]);
        assert!(!wanted(&tracking, 2.0));

        let mut custom = o.clone();
        custom.extraction = ExtractionProfile::Custom(ExtractionOptions::Ccl {
            sigma_threshold: 10.0,
            max_centroids: 100,
        });
        assert!(!wanted(&custom, 2.0));

        let mut off = o;
        off.retry_alternate_profile = false;
        assert!(!wanted(&off, 2.0));
    }

    /// An outcome with nothing but its status, all `attempt_all` looks at
    fn outcome(status: SolveStatus) -> SolveOutcome {
        SolveOutcome {
            status,
            solution: None,
            centroids: Vec::new(),
            timing: Timing {
                extract_ms: 0.0,
                solve_ms: 0.0,
                total_ms: 0.0,
            },
            extraction_retried: false,
            median_elongation: None,
            observation_unix_ms: None,
            observer: None,
            sky_masked: false,
        }
    }

    /// The step that wins is the first in order, not the first to finish: step 5 solves at once,
    /// step 2 a while later, and the outcomes end at step 2 all the same
    #[test]
    fn the_first_step_that_solves_wins_whatever_finishes_first() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        let steps: Vec<usize> = (0..12).collect();
        for _ in 0..20 {
            let outs = attempt_all(&steps, &pool, |&i| {
                if i == 2 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Ok(outcome(if i == 2 || i == 5 {
                    SolveStatus::Ok
                } else {
                    SolveStatus::NoMatch
                }))
            })
            .unwrap();
            let statuses: Vec<_> = outs.iter().map(|o| o.status).collect();
            assert_eq!(
                statuses,
                [SolveStatus::NoMatch, SolveStatus::NoMatch, SolveStatus::Ok]
            );
        }
        // None solves: every step was tried
        let outs = attempt_all(&steps, &pool, |_| Ok(outcome(SolveStatus::TooFew))).unwrap();
        assert_eq!(outs.len(), steps.len());
    }
}
