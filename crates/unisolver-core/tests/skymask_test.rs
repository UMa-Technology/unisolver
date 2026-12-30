//! A wide frame between two lit walls, as a street or a courtyard is at night: the walls' texture
//! and their bright blobs (windows, lamps, leaves) outshine every star, and the strip of sky
//! between them does not carry the solve. When every other step has failed, the sky-mask
//! fallback (`SolveOptions::sky_mask`, on by default) paints the walls over with sky background
//! and noise and solves the frame once more with a short search. Narrow fields, tracking and
//! frames that solve never take it.
use std::time::Instant;
use unisolver_core::*;
use unisolver_synth as synth;

const W: u32 = 1024;
const H: u32 = 768;
const RA: f64 = 150.0;
const DEC: f64 = 20.0;
/// The walls cover the left and the right 36% of the frame; a 28%-wide strip of sky stays
/// between them
const WALL_LEFT: u32 = W * 36 / 100;
const WALL_RIGHT: u32 = W - W * 36 / 100;

fn solver() -> Solver {
    Solver::from_file(&synth::test_db_file("unisolver_core_test.db")).unwrap()
}

fn luma(img: Vec<f32>) -> Frame {
    Frame {
        width: W,
        height: H,
        row_stride_bytes: None,
        pixels: PixelData::LumaF32(img),
    }
}

/// The test sky at (RA, DEC), 30° across (inside the 15–40° test database), with the test
/// catalog's stars or without any (the same background and noise either way)
fn sky(stars: bool) -> Vec<f32> {
    let catalog = synth::test_db().star_catalog.stars();
    synth::render(
        if stars { catalog } else { &[] },
        &synth::look_at(RA, DEC, 10.0),
        30.0,
        W,
        H,
        &synth::RenderParams::default(),
        3,
    )
}

fn in_wall(x: i64) -> bool {
    x < WALL_LEFT as i64 || x >= WALL_RIGHT as i64
}

/// `img` behind the walls. They are opaque, so their pixels keep only the sky's background and
/// noise, and add +600 over it, a 40-px sinusoid texture (amplitude 600 along each axis: lit
/// stone and dark windows) and a blob every 12 px, a disc 3–8 px across holding a flux of
/// 300 000–600 000, above the brightest star's 200 000.
fn behind_walls(mut img: Vec<f32>) -> Frame {
    let bare = sky(false);
    let tau = std::f32::consts::TAU;
    for y in 0..H as usize {
        for x in (0..W as usize).filter(|&x| in_wall(x as i64)) {
            let texture = 600.0 * ((tau * x as f32 / 40.0).sin() + (tau * y as f32 / 40.0).sin());
            img[y * W as usize + x] = bare[y * W as usize + x] + 600.0 + texture;
        }
    }
    for j in 0..H / 12 {
        for i in (0..W / 12).filter(|&i| in_wall((i * 12 + 6) as i64)) {
            let (cx, cy) = ((i * 12 + 6) as i64, (j * 12 + 6) as i64);
            let d = 3.0 + ((i + 2 * j) % 6) as f32;
            let flux = 300_000.0 * (1.0 + ((i * 7 + j * 13) % 11) as f32 / 10.0);
            let r = (d / 2.0) as i64;
            let disc: Vec<(i64, i64)> = (-r..=r)
                .flat_map(|dy| (-r..=r).map(move |dx| (dx, dy)))
                .filter(|&(dx, dy)| ((dx * dx + dy * dy) as f32) <= d * d / 4.0)
                .collect();
            let level = flux / disc.len() as f32;
            for (dx, dy) in disc.into_iter().filter(|&(dx, _)| in_wall(cx + dx)) {
                img[(cy + dy) as usize * W as usize + (cx + dx) as usize] += level;
            }
        }
    }
    luma(img)
}

/// The walls over the starry sky
fn frame() -> Frame {
    behind_walls(sky(true))
}

/// The same walls over a sky without stars
fn starless_frame() -> Frame {
    behind_walls(sky(false))
}

fn assert_near(s: SolvedGeometry, ra: f64, dec: f64, tol_deg: f64) {
    let dra = ((s.ra_deg - ra + 540.0).rem_euclid(360.0) - 180.0) * dec.to_radians().cos();
    assert!(
        dra.abs() < tol_deg && (s.dec_deg - dec).abs() < tol_deg,
        "ra/dec=({}, {})",
        s.ra_deg,
        s.dec_deg
    );
}

/// The frame of `spread_test`: a lit foreground of 143 blobs in the bottom-left corner, which
/// the spread centroids solve past on their own
fn spread_frame() -> Frame {
    let mut img = sky(true);
    let (s2, r) = (2.0f32 * 1.5 * 1.5, 8i64);
    for gy in 0..13u32 {
        for gx in 0..11u32 {
            let px = 12.0 + gx as f32 * 26.0 + ((gx * 7 + gy * 3) % 4) as f32;
            let py = 432.0 + gy as f32 * 26.0 + ((gx * 5 + gy * 11) % 4) as f32;
            let flux = 300_000.0 * (1.0 + ((gx * 13 + gy * 17) % 10) as f32 / 10.0);
            let norm = flux / (std::f32::consts::PI * s2);
            let (ix, iy) = (px.round() as i64, py.round() as i64);
            for yy in (iy - r).max(0)..=(iy + r).min(H as i64 - 1) {
                for xx in (ix - r).max(0)..=(ix + r).min(W as i64 - 1) {
                    let (dx, dy) = (xx as f32 - px, yy as f32 - py);
                    img[yy as usize * W as usize + xx as usize] +=
                        norm * (-(dx * dx + dy * dy) / s2).exp();
                }
            }
        }
    }
    luma(img)
}

fn solve_spread_frame(sky_mask: bool) -> SolveOutcome {
    let mut o = SolveOptions::new(30.0);
    o.sky_mask = sky_mask;
    solver().solve(&spread_frame(), &o).unwrap()
}

/// Wall-clock time (ms) of a single solve of `frame` at 30°
fn time_solve(frame: &Frame, sky_mask: bool) -> f32 {
    let s = solver();
    let mut o = SolveOptions::new(30.0);
    o.sky_mask = sky_mask;
    let t = Instant::now();
    s.solve(frame, &o).unwrap();
    t.elapsed().as_secs_f32() * 1000.0
}

#[test]
fn the_wall_defeats_the_engine_without_the_mask() {
    let mut o = SolveOptions::new(30.0);
    o.sky_mask = false;
    let out = solver().solve(&frame(), &o).unwrap();
    assert!(!matches!(out.status, SolveStatus::Ok), "{:?}", out.status);
    assert!(!out.sky_masked);
}

#[test]
fn the_mask_solves_it() {
    let out = solver().solve(&frame(), &SolveOptions::new(30.0)).unwrap();
    assert!(matches!(out.status, SolveStatus::Ok), "{:?}", out.status);
    assert!(out.sky_masked);
    assert_near(out.solution.unwrap(), RA, DEC, 0.05);
}

#[test]
fn the_ladder_takes_it_too() {
    let presets = [
        FovPreset {
            fov_deg: 30.0,
            max_error_deg: 5.0,
        },
        FovPreset {
            fov_deg: 22.0,
            max_error_deg: 4.0,
        },
    ];
    let (out, attempts) = solver()
        .solve_with_fov_presets(&frame(), &SolveOptions::new(30.0), &presets)
        .unwrap();
    assert!(
        matches!(out.status, SolveStatus::Ok) && out.sky_masked,
        "{attempts:?}"
    );
    // The fallback's attempts follow the ladder's, and its last one solved
    let (last, earlier) = attempts.split_last().unwrap();
    assert!(matches!(last.status, SolveStatus::Ok), "{attempts:?}");
    assert!(
        earlier.iter().all(|a| !matches!(a.status, SolveStatus::Ok)),
        "{attempts:?}"
    );
}

#[test]
fn frames_that_solve_never_take_it() {
    // the spread_test frame solves on its own: the same solution with the mask on or off
    let (on, off) = (solve_spread_frame(true), solve_spread_frame(false));
    assert!(!on.sky_masked);
    assert_eq!(
        on.solution.unwrap().num_matches,
        off.solution.unwrap().num_matches
    );
}

#[test]
fn narrow_fields_and_tracking_never_take_it() {
    // below spread::MIN_FOV_DEG
    let mut o = SolveOptions::new(8.0);
    assert!(!solver().solve(&frame(), &o).unwrap().sky_masked);
    o = SolveOptions::new(30.0);
    o.attitude_hint = Some([1.0, 0.0, 0.0, 0.0]);
    assert!(!solver().solve(&frame(), &o).unwrap().sky_masked);
}

#[test]
fn no_stars_left_means_no_solve() {
    // the same walls over a sky rendered without stars
    let out = solver()
        .solve(&starless_frame(), &SolveOptions::new(30.0))
        .unwrap();
    assert!(!matches!(out.status, SolveStatus::Ok), "{:?}", out.status);
}

/// The positions of an outcome's centroids
fn centroids(o: &SolveOutcome) -> Vec<(f64, f64)> {
    o.centroids.iter().map(|c| (c.x, c.y)).collect()
}

/// When the masked frame does not solve either, the failure is the frame's own, as with the
/// mask off: the single solve returns its outcome (the centroids of the frame, not of the masked
/// frame), and the ladder adds the masked attempts after its own, which stay as they were
#[test]
fn a_failed_masked_solve_keeps_the_original_failure() {
    let mut off = SolveOptions::new(30.0);
    off.sky_mask = false;
    let on = SolveOptions::new(30.0);
    let (plain, r) = (
        solver().solve(&starless_frame(), &off).unwrap(),
        solver().solve(&starless_frame(), &on).unwrap(),
    );
    assert!(!matches!(r.status, SolveStatus::Ok), "{:?}", r.status);
    assert_eq!(r.status, plain.status);
    assert!(!r.sky_masked);
    assert_eq!(centroids(&r), centroids(&plain));

    let presets = [
        FovPreset {
            fov_deg: 30.0,
            max_error_deg: 5.0,
        },
        FovPreset {
            fov_deg: 22.0,
            max_error_deg: 4.0,
        },
    ];
    let route = |a: &[FovAttempt]| -> Vec<(f32, SolveStatus)> {
        a.iter().map(|a| (a.fov_deg, a.status)).collect()
    };
    let ladder = |o: &SolveOptions| {
        solver()
            .solve_with_fov_presets(&starless_frame(), o, &presets)
            .unwrap()
    };
    let ((plain, plain_attempts), (r, attempts)) = (ladder(&off), ladder(&on));
    assert!(!matches!(r.status, SolveStatus::Ok), "{attempts:?}");
    assert_eq!(r.status, plain.status);
    assert!(!r.sky_masked);
    assert_eq!(centroids(&r), centroids(&plain));
    assert!(attempts.len() > plain_attempts.len(), "{attempts:?}");
    assert_eq!(
        route(&attempts[..plain_attempts.len()]),
        route(&plain_attempts)
    );
}

#[test]
fn known_fov_fallback_is_capped() {
    // A smoke check of the time the fallback adds: a starless wall frame fails within 2x the time
    // of the same frame with sky_mask off. Its few detections end the search early with or
    // without the pattern cap, so the cap itself is pinned by the solver's unit test
    // `the_known_fov_fallback_carries_its_pattern_cap`.
    let (t_on, t_off) = (
        time_solve(&starless_frame(), true),
        time_solve(&starless_frame(), false),
    );
    assert!(t_on < 2.0 * t_off + 300.0, "{t_on} ms vs {t_off} ms");
}

/// A pool holding only the test database
fn pool() -> SolverPool {
    let mut pool = SolverPool::new().unwrap();
    pool.register(&synth::test_db_file("unisolver_core_test.db"))
        .unwrap();
    pool
}

#[test]
fn the_pool_masks_wide_frames() {
    let r = pool()
        .solve_auto(&frame(), &SolveOptions::new(30.0), &[])
        .unwrap();
    assert!(matches!(r.outcome.status, SolveStatus::Ok) && r.outcome.sky_masked);
    assert!(r.db.is_some());
    assert_near(r.outcome.solution.unwrap(), RA, DEC, 0.05);
}

/// `PoolOutcome::extract_count` counts the masked frame's extraction too
#[test]
fn the_pool_counts_the_masked_frames_extraction() {
    let mut off = SolveOptions::new(30.0);
    off.sky_mask = false;
    let plain = pool().solve_auto(&frame(), &off, &[]).unwrap();
    let r = pool()
        .solve_auto(&frame(), &SolveOptions::new(30.0), &[])
        .unwrap();
    assert!(r.outcome.sky_masked);
    // one extraction of the frame serves every rung, and one of the masked frame the fallback
    assert_eq!(
        (plain.extract_count, r.extract_count),
        (1, 2),
        "{:?}",
        r.attempts
    );
}

/// The pool's failure is its own too: the attempts with the mask off, then the masked ones
#[test]
fn the_pool_keeps_its_own_failure_when_the_mask_fails() {
    let mut off = SolveOptions::new(30.0);
    off.sky_mask = false;
    let plain = pool().solve_auto(&starless_frame(), &off, &[]).unwrap();
    let r = pool()
        .solve_auto(&starless_frame(), &SolveOptions::new(30.0), &[])
        .unwrap();
    assert!(
        !matches!(r.outcome.status, SolveStatus::Ok) && !r.outcome.sky_masked && r.db.is_none()
    );
    assert_eq!(r.outcome.status, plain.outcome.status);
    assert_eq!(centroids(&r.outcome), centroids(&plain.outcome));
    let route = |a: &[PoolAttempt]| -> Vec<(String, f32, SolveStatus)> {
        a.iter()
            .map(|a| (a.db.clone(), a.fov_deg, a.status))
            .collect()
    };
    assert!(r.attempts.len() > plain.attempts.len(), "{:?}", r.attempts);
    assert_eq!(
        route(&r.attempts[..plain.attempts.len()]),
        route(&plain.attempts)
    );
}

#[test]
fn stats_time_both_steps() {
    let s = unisolver_core::test_support::sky_mask_stats(&frame(), ExtractionProfile::CleanSensor)
        .unwrap();
    assert!(s.applies && s.build_ms > 0.0 && s.fill_ms > 0.0 && s.extract_ms > 0.0);
    assert!((0.2..=0.4).contains(&s.sky_fraction), "{}", s.sky_fraction);
}

/// A calibrated camera makes the FOV known: the pool tries the tier covering it once on the
/// frame and once on the masked frame, as a single solve does
#[test]
fn the_pool_masks_with_a_known_fov_too() {
    let mut o = SolveOptions::new(30.0);
    o.camera = Some(CameraParams::from_horizontal_fov(30.0, W, H).unwrap());
    let route = |r: &PoolOutcome| -> Vec<(f32, SolveStatus)> {
        r.attempts.iter().map(|a| (a.fov_deg, a.status)).collect()
    };
    let r = pool().solve_auto(&frame(), &o, &[]).unwrap();
    assert!(
        matches!(r.outcome.status, SolveStatus::Ok) && r.outcome.sky_masked,
        "{:?}",
        r.attempts
    );
    assert_eq!(
        route(&r),
        [(30.0, SolveStatus::NoMatch), (30.0, SolveStatus::Ok)]
    );
    assert!(r.db.is_some());
    assert_near(r.outcome.solution.unwrap(), RA, DEC, 0.05);

    // Nothing to solve behind the walls: the pool keeps its own failure and adds one attempt
    let mut off = o.clone();
    off.sky_mask = false;
    let plain = pool().solve_auto(&starless_frame(), &off, &[]).unwrap();
    let r = pool().solve_auto(&starless_frame(), &o, &[]).unwrap();
    assert!(
        !matches!(r.outcome.status, SolveStatus::Ok),
        "{:?}",
        r.attempts
    );
    assert_eq!(r.outcome.status, plain.outcome.status);
    assert!(!r.outcome.sky_masked && r.db.is_none());
    assert_eq!(
        r.attempts.len(),
        plain.attempts.len() + 1,
        "{:?}",
        r.attempts
    );
    assert_eq!(route(&r)[..plain.attempts.len()], route(&plain)[..]);
}
