//! Central-region fallback for wide frames whose edges the lens bends.
//!
//! A wide security or meteor camera bends its edges far: the one this was built on spans 86°
//! across where a pinhole of its centre gives 68°, and puts Betelgeuse 55 px inside where that
//! pinhole puts it, 640 px from the centre. The pinhole pattern match takes stars from the whole
//! frame and finds no pattern: on 44 frames of that camera the full-frame ladder solved 2. A
//! centred crop of the same frames, nearly rectilinear, solved 39. So when the full-frame ladder
//! has failed, its wide rungs are tried again on the centroids of the frame's centre only, as if
//! the frame were that crop (the same detections, no second extraction), and a solve there is
//! carried over the whole frame ([`carry`]): tracking under a tight match radius, then a lens
//! grown outward from the centre (`barrel`). The fallback solved 43 of the 44, each with a lens
//! that fits its stars to about a pixel over the whole frame.
//!
//! The centre spans about [`CROP_FOV_DEG`] at each rung's scale (the measured crops solved
//! best at 28°: 960 × 720 px, about 37°, solved 24 of the 44). Only rungs of at least
//! [`MIN_RUNG_FOV_DEG`] take it: narrower lenses bend their edges by a few pixels at most,
//! which the full-frame match tolerates. A wide frame that does solve on the whole frame but
//! scatters its stars as a bent lens does is carried over again the same way ([`regrow`]).
use crate::outcome::{SolveOutcome, SolveStatus, Timing};
use crate::solver::{Extracted, Extraction, Refine};
use crate::{CameraParams, DistortionParams, FovPreset, Result, SolveOptions};
use std::time::Instant;
use tetra3::{Centroid, SolveConfig, SolverDatabase};

/// The angular width of the centre the fallback solves, at each rung's scale
pub(crate) const CROP_FOV_DEG: f32 = 28.0;
/// Rungs at least this wide take the fallback
pub(crate) const MIN_RUNG_FOV_DEG: f32 = 50.0;
/// The centre of a lens bends less than the pinhole model of the whole frame predicts: its
/// own FOV can be this much narrower than a pinhole of the frame's FOV gives
const CENTRE_MAGNIFICATION: f32 = 0.9;
/// The centre is at least this many pixels across, or it holds too few stars to match
const MIN_CROP_PX: u32 = 256;
/// Lens fit rounds after the centre's solve: each reaches further out than the last
const LENS_ROUNDS: usize = 4;
/// Centroids the whole frame's solve takes: the solve's verification looks at as many
/// (`verification_stars_per_fov`)
const FULL_CENTROIDS: usize = 150;
/// Match radii (pixels) of the whole frame's tracking solves, in turn
const MATCH_RADII_PX: [f64; 3] = [12.0, 6.0, 4.0];
/// Fewer stars matched under the tight radius keep the looser solve
const MIN_TIGHT_MATCHES: u32 = 12;

/// A rung of the fallback: the centred crop's size and the FOV ladder rung it solves with
#[derive(Debug, Clone, Copy)]
pub(crate) struct Rung {
    /// The full-frame rung it stands for
    pub full: FovPreset,
    /// The crop's rung (horizontal FOV across the crop)
    pub crop: FovPreset,
    pub width: u32,
    pub height: u32,
}

/// Whether a solve with `opts` may take the fallback: switched on, blind (no camera, no
/// tracking hint)
pub(crate) fn applies(opts: &SolveOptions) -> bool {
    opts.solve_centre && opts.camera.is_none() && opts.attitude_hint.is_none()
}

/// The fallback's rungs for a `width` × `height` frame and its full-frame `ladder`: one per
/// rung at least [`MIN_RUNG_FOV_DEG`] wide, in the ladder's order
pub(crate) fn rungs(ladder: &[FovPreset], width: u32, height: u32) -> Vec<Rung> {
    let mut out: Vec<Rung> = Vec::new();
    for p in ladder.iter().filter(|p| p.fov_deg >= MIN_RUNG_FOV_DEG) {
        let Some(r) = rung(*p, width, height) else {
            continue;
        };
        if !out.iter().any(|q| crate::solver::same_rung(&q.full, p)) {
            out.push(r);
        }
    }
    out
}

/// Focal length (pixels) of a pinhole `width` pixels wide spanning `fov_deg`
fn focal_px(fov_deg: f32, width: u32) -> f64 {
    width as f64 / 2.0 / (fov_deg as f64 / 2.0).to_radians().tan()
}

/// FOV across `px` pixels of a pinhole with focal length `f` pixels
fn fov_across(px: u32, f: f64) -> f32 {
    (2.0 * (px as f64 / 2.0 / f).atan()).to_degrees() as f32
}

fn rung(full: FovPreset, width: u32, height: u32) -> Option<Rung> {
    let lo = (full.fov_deg - full.max_error_deg).max(1.0);
    let hi = (full.fov_deg + full.max_error_deg).min(170.0);
    // The crop spans CROP_FOV_DEG at the rung's own scale; even margins keep it centred
    let half = (CROP_FOV_DEG as f64 / 2.0).to_radians().tan();
    let even = |v: f64, max: u32| -> u32 { ((v / 2.0).round() as u32 * 2).min(max - max % 2) };
    let cw = even(half * focal_px(full.fov_deg, width) * 2.0, width / 2);
    let ch = even(cw as f64 * 0.75, height);
    if cw < MIN_CROP_PX || ch < MIN_CROP_PX * 3 / 4 {
        return None;
    }
    // The crop's FOV over the rung's whole tolerance, and narrower again for the centre's
    // magnification
    let crop_lo = fov_across(cw, focal_px(lo, width)) * CENTRE_MAGNIFICATION;
    let crop_hi = fov_across(cw, focal_px(hi, width));
    Some(Rung {
        full,
        crop: FovPreset {
            fov_deg: (crop_lo + crop_hi) / 2.0,
            max_error_deg: (crop_hi - crop_lo) / 2.0,
        },
        width: cw,
        height: ch,
    })
}

/// The detections inside the centred `rung` crop, chosen as a solve of a frame that size would
/// choose them (spread over it, see `spread`). Centre-origin coordinates are the same in the
/// crop and the frame. Empty for the fast extraction, which keeps no list of every detection.
pub(crate) fn crop(extraction: &Extraction, rung: &Rung, opts: &SolveOptions) -> Extracted {
    let all = extraction.all.as_deref().unwrap_or_default();
    let (hw, hh) = (rung.width as f32 / 2.0, rung.height as f32 / 2.0);
    let inside: Vec<Centroid> = all
        .iter()
        .filter(|c| c.x.abs() < hw && c.y.abs() < hh)
        .cloned()
        .collect();
    let max = match opts.extraction.resolve() {
        crate::ExtractionOptions::Ccl { max_centroids, .. }
        | crate::ExtractionOptions::Fast { max_centroids, .. } => max_centroids,
    };
    let chosen = if opts.spread_wide {
        crate::spread::select(&inside, rung.width, rung.height, max)
    } else {
        inside[..inside.len().min(max)].to_vec()
    };
    Extracted::new(
        chosen,
        rung.width,
        rung.height,
        extraction.brightest.extract_ms,
    )
}

/// The whole frame's list for carrying a centre's solve over it: up to [`FULL_CENTROIDS`] of
/// every detection, spread over the frame (see `spread`); `fallback` for the fast extraction,
/// which keeps no list of every detection
pub(crate) fn whole_frame(
    extraction: &Extraction,
    w: u32,
    h: u32,
    fallback: &Extracted,
) -> Extracted {
    match &extraction.all {
        Some(all) => Extracted::new(
            crate::spread::select(all, w, h, FULL_CENTROIDS),
            w,
            h,
            extraction.brightest.extract_ms,
        ),
        None => Extracted::new(fallback.centroids.clone(), w, h, fallback.extract_ms),
    }
}

/// One attempt of the fallback: the centre's solve under `cfg` (built for the crop), and on
/// success the whole frame's from it over `full` ([`whole_frame`]). The outcome is the whole
/// frame's; a centre that solved but whose solve does not carry over to the frame counts as
/// NoMatch.
#[allow(clippy::too_many_arguments)]
pub(crate) fn attempt(
    db: &SolverDatabase,
    centre: &Extracted,
    full: &Extracted,
    all: &[Centroid],
    cfg: &SolveConfig,
    w: u32,
    h: u32,
    refine: Refine,
    t_total: Instant,
) -> Result<SolveOutcome> {
    let t_solve = Instant::now();
    let solved = db.solve_from_centroids(&centre.centroids, cfg);
    let (status, solution) = match solved {
        Ok(sol) => match carry(db, full, all, cfg, w, h, &sol, refine) {
            Some(g) => (SolveStatus::Ok, Some(g)),
            None => (SolveStatus::NoMatch, None),
        },
        Err(f) => (
            match f.status {
                tetra3::SolveStatus::Timeout => SolveStatus::Timeout,
                tetra3::SolveStatus::TooFew => SolveStatus::TooFew,
                _ => SolveStatus::NoMatch,
            },
            None,
        ),
    };
    let ok = solution.is_some();
    Ok(SolveOutcome {
        status,
        solution,
        // The whole frame's list on success (the matches index it), the centre's otherwise
        centroids: if ok {
            full.topleft.clone()
        } else {
            centre.topleft.clone()
        },
        timing: Timing {
            extract_ms: full.extract_ms,
            solve_ms: t_solve.elapsed().as_secs_f32() * 1000.0,
            total_ms: t_total.elapsed().as_secs_f32() * 1000.0,
        },
        extraction_retried: false,
        median_elongation: full.median_elongation,
        observation_unix_ms: None,
        observer: None,
        sky_masked: false,
    })
}

/// A solve of the whole frame whose stars scatter further than this (pixels rms) without a
/// fitted lens may have a lens bending more than `lens` fits
const BENT_RMSE_PX: f64 = 3.0;

/// A wide solve of the whole frame (`inner`, from `picked`) whose lens `lens` could not fit and
/// whose stars scatter by more than [`BENT_RMSE_PX`]: carried over the frame again as a centre's
/// solve is ([`carry`]), and replaced when that grows a lens. Two frames of the meteor camera
/// solved on the whole frame so, matching chance pairs at 7 px rms while its edges lay up to
/// 150 px off. Other solves pass through untouched.
#[allow(clippy::too_many_arguments)]
pub(crate) fn regrow(
    db: &SolverDatabase,
    inner: crate::solver::SolveInner,
    extraction: &Extraction,
    picked: &Extracted,
    cfg: &SolveConfig,
    w: u32,
    h: u32,
    refine: Refine,
    t_total: Instant,
) -> crate::solver::SolveInner {
    let (mut out, raw) = inner;
    let Some(((sol, _), g)) = raw.as_ref().zip(out.solution.as_ref()) else {
        return (out, raw);
    };
    let rmse_px = g.rmse_arcsec as f64 / g.wcs.scale_arcsec_per_px();
    let bent = refine.lens
        && !g.lens_fitted
        && g.fov_deg >= MIN_RUNG_FOV_DEG
        && rmse_px > BENT_RMSE_PX
        && extraction.all.is_some();
    if !bent {
        return (out, raw);
    }
    let t = Instant::now();
    let full = whole_frame(extraction, w, h, picked);
    let all = extraction.all.as_deref().unwrap_or_default();
    match carry(db, &full, all, cfg, w, h, sol, refine) {
        Some(g2) if g2.lens_fitted => {
            out.solution = Some(g2);
            out.centroids = full.topleft;
            out.timing.solve_ms += t.elapsed().as_secs_f32() * 1000.0;
            out.timing.total_ms = t_total.elapsed().as_secs_f32() * 1000.0;
            // The raw solve (calibration's input) stays the pinhole one, with its own centroids
            (out, raw)
        }
        _ => (out, raw),
    }
}

/// A pinhole camera with `focal_px`, centred on a `w` × `h` frame
fn pinhole(focal_px: f64, parity_flip: bool, w: u32, h: u32) -> CameraParams {
    CameraParams {
        focal_length_px: focal_px,
        principal_point: ((w as f64 - 1.0) / 2.0, (h as f64 - 1.0) / 2.0),
        parity_flip,
        distortion: DistortionParams::None,
    }
}

/// The whole frame's solve from `sol` (a centre's, or a whole frame's that a bent lens left
/// loose), in three steps:
/// 1. tracking over `full` with its attitude and focal length under match radii of 12, 6 and
///    4 px in turn ([`MATCH_RADII_PX`]), each from the last solve that held. The solve's own
///    radius (1% of the FOV, 17 px across a 75° frame) also pairs faint detections with catalog
///    stars they are not, and on the meteor camera those chance pairs left the solve 5–15 px off
///    even at the centre. When no radius holds, the solve's own radius is used;
/// 2. a lens grown outward from that centre over `all` the detections (`barrel`), tracked over
///    the frame under the tight radius;
/// 3. without a grown lens, the lens fitted to the matched stars (`lens`), round after round
///    while it improves.
#[allow(clippy::too_many_arguments)]
fn carry(
    db: &SolverDatabase,
    full: &Extracted,
    all: &[Centroid],
    cfg: &SolveConfig,
    w: u32,
    h: u32,
    sol: &tetra3::Solution,
    refine: Refine,
) -> Option<crate::SolvedGeometry> {
    let camera = pinhole(sol.camera_model.focal_length_px, sol.parity_flip, w, h);
    // The fields tracking reads (`lens::track`), with a match radius of `px` pixels
    let with_radius = |px: f64, f: f64| -> Option<SolveConfig> {
        let fov_rad = 2.0 * (w as f64 / 2.0 / f).atan();
        Some(SolveConfig {
            match_radius: (px / (fov_rad * f)) as f32,
            match_threshold: cfg.match_threshold,
            solve_timeout_ms: cfg.solve_timeout_ms,
            observer_velocity_km_s: cfg.observer_velocity_km_s,
            pattern_checking_stars: cfg.pattern_checking_stars,
            ..SolveConfig::with_camera_model(camera.to_tetra3(w, h).ok()?)
        })
    };
    // Tighten from the centre's solve, each radius tracking from the last solve that held
    let mut best: Option<(tetra3::Solution, crate::SolvedGeometry)> = None;
    for px in MATCH_RADII_PX {
        let (from, f) = best
            .as_ref()
            .map_or((sol, camera.focal_length_px), |(s, g)| {
                (s, g.wcs.camera.focal_length_px)
            });
        let tight = with_radius(px, f)?;
        let camera = pinhole(f, from.parity_flip, w, h);
        match crate::lens::track(db, full, &tight, w, h, from, &camera) {
            Some(r) if r.1.num_matches >= MIN_TIGHT_MATCHES => best = Some(r),
            _ if best.is_none() => {}
            _ => break,
        }
    }
    let tight = with_radius(
        MATCH_RADII_PX[MATCH_RADII_PX.len() - 1],
        best.as_ref().map_or(camera.focal_length_px, |(_, g)| {
            g.wcs.camera.focal_length_px
        }),
    )?;
    // None held: the solve's own radius, as wide as a pinhole of the centre needs at the edges
    let (mut s, mut g) = match best {
        Some(r) => r,
        None => crate::lens::track(db, full, cfg, w, h, sol, &camera)?,
    };
    if !refine.lens {
        return Some(g);
    }
    if let Some(grown) = crate::barrel::grow(db, &g, all, w, h) {
        if let Some((_, mut g2)) = crate::lens::track(db, full, &tight, w, h, &s, &grown.camera) {
            g2.lens_fitted = true;
            return Some(g2);
        }
    }
    for _ in 0..LENS_ROUNDS {
        let Some(next) = crate::lens::refine(db, full, &tight, w, h, &s, &g) else {
            break;
        };
        (s, g) = next;
    }
    Some(g)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1920 × 1080 meteor camera: the 70° rung's centre is 28° across at its scale, 4:3, centred
    /// with even margins; rungs narrower than 50° take no centre
    #[test]
    fn rungs_of_a_wide_landscape_frame() {
        let r = rungs(&crate::aspect_ladder(1920, 1080), 1920, 1080);
        let fovs: Vec<f32> = r.iter().map(|r| r.full.fov_deg).collect();
        assert_eq!(fovs, [70.0, 55.0, 105.0]);
        let r70 = r[0];
        assert_eq!((r70.width % 2, r70.height % 2), (0, 0));
        assert_eq!(r70.width, 684); // 1920 · tan 14° / tan 35°
        assert!((r70.height as f32 / r70.width as f32 - 0.75).abs() < 0.01);
        // A 75° frame (0.039°/px) spans about 28° across the crop: within the rung
        let c = r70.crop;
        let truth = 0.0389 * r70.width as f32;
        assert!(
            (c.fov_deg - truth).abs() <= c.max_error_deg,
            "{c:?} vs {truth}"
        );
        // The crop never takes more than half the frame's width
        assert!(r.iter().all(|r| r.width <= 960));
    }

    /// Small frames give centres too small to hold a pattern
    #[test]
    fn small_frames_take_no_centre() {
        assert!(rungs(&crate::aspect_ladder(480, 360), 480, 360).is_empty());
        // 640 px across: only the 55° rung's centre (306 px) is large enough
        let r = rungs(&crate::aspect_ladder(640, 480), 640, 480);
        assert_eq!(r.iter().map(|r| r.width).collect::<Vec<_>>(), [306]);
    }
}
