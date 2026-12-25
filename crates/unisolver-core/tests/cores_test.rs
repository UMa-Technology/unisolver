//! A narrow field under nebulosity, as a telescope's stacked and stretched preview is: the
//! clumps pass the regular thresholds (σ10, σ5), swallow the stars that lie on them and outweigh
//! the rest, so no pattern of the brightest detections is a pattern of stars. When every other
//! step has failed, the engine raises the threshold until only the stars' cores are left and
//! solves from those (`SolveOptions::retry_alternate_profile`, on by default). Wide fields,
//! tracking, custom extraction and frames that solve never take it.
use unisolver_core::*;
use unisolver_synth as synth;

const W: u32 = 1024;
const H: u32 = 768;
const RA: f64 = 250.0;
const DEC: f64 = -20.0;
/// Inside the 8–15° test database, below the 10° under which the fallback applies
const FOV: f32 = 9.0;
const WIDE: &str = "unisolver_15_40";
const NARROW: &str = "unisolver_8_15";

/// Both tiers in a private directory, written once and moved into place (tests run in parallel)
fn tier_dir() -> &'static std::path::Path {
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join("unisolver_cores_test");
        std::fs::create_dir_all(&dir).unwrap();
        for (name, db) in [(WIDE, synth::test_db()), (NARROW, synth::narrow_test_db())] {
            let dst = dir.join(format!("{name}.db"));
            let tmp = dir.join(format!("{name}.db.tmp{}", std::process::id()));
            db.save_to_file(tmp.to_str().unwrap()).unwrap();
            std::fs::rename(&tmp, &dst).unwrap();
        }
        dir
    })
    .as_path()
}

fn solver() -> Solver {
    Solver::from_file(tier_dir().join(format!("{NARROW}.db")).to_str().unwrap()).unwrap()
}

fn pool() -> SolverPool {
    let (p, skipped) = SolverPool::open_dir(tier_dir().to_str().unwrap()).unwrap();
    assert!(skipped.is_empty(), "skipped: {skipped:?}");
    p
}

fn luma(img: Vec<f32>) -> Frame {
    Frame {
        width: W,
        height: H,
        row_stride_bytes: None,
        pixels: PixelData::LumaF32(img),
    }
}

/// `stars` seen from (RA, DEC), `FOV` across
fn sky(stars: &[tetra3::Star]) -> Vec<f32> {
    synth::render(
        stars,
        &synth::look_at(RA, DEC, 15.0),
        FOV,
        W,
        H,
        &synth::RenderParams::default(),
        5,
    )
}

/// The narrow test database's own sky
fn known_sky() -> Vec<f32> {
    sky(synth::narrow_test_db().star_catalog.stars())
}

/// A stretch as previews have it: everything above `CLIP` over the background is clipped, so a
/// bright star is a flat disc a few pixels across rather than a peak of thousands
const CLIP: f32 = 400.0;
const BACKGROUND: f32 = 100.0;

/// `img` stretched and under nebulosity. The nebula covers the middle half of the frame's
/// width: a clump every 40 px, a Gaussian 9–13 px wide (σ) and 50–120 above the background at
/// its centre, so each holds 25 000–125 000 in all, more than the clipped disc of the brightest
/// star (about 23 000). The sky on both sides stays dark.
fn under_nebulosity(mut img: Vec<f32>) -> Frame {
    for p in &mut img {
        *p = p.min(BACKGROUND + CLIP);
    }
    for j in 0..H / 40 {
        for i in (W / 4) / 40..(W * 3 / 4) / 40 {
            let px = (i * 40 + 16 + (i * 7 + j * 3) % 9) as f32;
            let py = (j * 40 + 16 + (i * 5 + j * 11) % 9) as f32;
            let sigma = 9.0 + ((i + 2 * j) % 5) as f32;
            let amplitude = 50.0 + 10.0 * ((i * 7 + j * 13) % 8) as f32;
            let r = (3.0 * sigma) as i64;
            let (ix, iy) = (px as i64, py as i64);
            for yy in (iy - r).max(0)..=(iy + r).min(H as i64 - 1) {
                for xx in (ix - r).max(0)..=(ix + r).min(W as i64 - 1) {
                    let (dx, dy) = (xx as f32 - px, yy as f32 - py);
                    img[yy as usize * W as usize + xx as usize] +=
                        amplitude * (-(dx * dx + dy * dy) / (2.0 * sigma * sigma)).exp();
                }
            }
        }
    }
    luma(img)
}

/// The database's stars under nebulosity
fn frame() -> Frame {
    under_nebulosity(known_sky())
}

/// The same nebulosity over stars no database knows (another random sky as dense): the star
/// cores are there, and nothing matches them
fn unknown_frame() -> Frame {
    under_nebulosity(sky(&synth::random_sky(30000, 99, 0.5, 9.0)))
}

fn assert_near(s: SolvedGeometry, tol_deg: f64) {
    let dra = ((s.ra_deg - RA + 540.0).rem_euclid(360.0) - 180.0) * DEC.to_radians().cos();
    assert!(
        dra.abs() < tol_deg && (s.dec_deg - DEC).abs() < tol_deg,
        "ra/dec=({}, {})",
        s.ra_deg,
        s.dec_deg
    );
}

/// The regular solve alone: no retry of any kind
fn without_retry(fov: f32) -> SolveOptions {
    let mut o = SolveOptions::new(fov);
    o.retry_alternate_profile = false;
    o
}

/// Two rungs inside the 8–15° database, one on each side of the 10° under which the fallback
/// applies
fn presets() -> [FovPreset; 2] {
    [
        FovPreset {
            fov_deg: 12.0,
            max_error_deg: 2.0,
        },
        FovPreset {
            fov_deg: 9.0,
            max_error_deg: 1.5,
        },
    ]
}

/// The positions of an outcome's centroids
fn centroids(o: &SolveOutcome) -> Vec<(f64, f64)> {
    o.centroids.iter().map(|c| (c.x, c.y)).collect()
}

#[test]
fn the_field_solves_without_the_nebulosity() {
    let out = solver()
        .solve(&luma(known_sky()), &SolveOptions::new(FOV))
        .unwrap();
    assert!(matches!(out.status, SolveStatus::Ok), "{:?}", out.status);
    assert!(!out.extraction_retried);
}

#[test]
fn nebulosity_defeats_both_profiles() {
    let mut o = without_retry(FOV);
    for profile in [ExtractionProfile::PhoneJpeg, ExtractionProfile::CleanSensor] {
        o.extraction = profile;
        let out = solver().solve(&frame(), &o).unwrap();
        assert!(!matches!(out.status, SolveStatus::Ok), "{:?}", out.status);
    }
}

#[test]
fn the_star_cores_solve_it() {
    let out = solver().solve(&frame(), &SolveOptions::new(FOV)).unwrap();
    assert!(matches!(out.status, SolveStatus::Ok), "{:?}", out.status);
    assert!(out.extraction_retried);
    assert_near(out.solution.unwrap(), 0.05);
}

#[test]
fn the_ladder_takes_it_too() {
    let (out, attempts) = solver()
        .solve_with_fov_presets(&frame(), &SolveOptions::new(FOV), &presets())
        .unwrap();
    assert!(
        matches!(out.status, SolveStatus::Ok) && out.extraction_retried,
        "{attempts:?}"
    );
    assert_near(out.solution.unwrap(), 0.05);
    // The fallback's attempts follow the ladder's, on the rung below 10° only, and its last
    // one solved
    let (plain, plain_attempts) = solver()
        .solve_with_fov_presets(&frame(), &without_retry(FOV), &presets())
        .unwrap();
    assert!(
        !matches!(plain.status, SolveStatus::Ok),
        "{plain_attempts:?}"
    );
    let (ladder, cores) = attempts.split_at(plain_attempts.len());
    assert!(
        ladder.iter().all(|a| !matches!(a.status, SolveStatus::Ok)),
        "{attempts:?}"
    );
    assert!(cores.iter().all(|a| a.fov_deg == 9.0), "{attempts:?}");
    assert!(
        matches!(cores.last().unwrap().status, SolveStatus::Ok),
        "{attempts:?}"
    );
}

/// Unknown FOV in a pool, without a ladder: each tier sweeps its own range, the fallback
/// searches the sweep's rungs below 10°, and the narrow tier solves it.
/// `PoolOutcome::extract_count` counts its extraction too.
#[test]
fn the_pool_takes_it_too() {
    let plain = pool()
        .solve_auto(&frame(), &without_retry(FOV), &[])
        .unwrap();
    assert!(!matches!(plain.outcome.status, SolveStatus::Ok));
    let r = pool()
        .solve_auto(&frame(), &SolveOptions::new(FOV), &[])
        .unwrap();
    assert!(
        matches!(r.outcome.status, SolveStatus::Ok) && r.outcome.extraction_retried,
        "{:?}",
        r.attempts
    );
    assert_eq!(r.db.as_deref(), Some(NARROW));
    assert_near(r.outcome.solution.unwrap(), 0.05);
    // the first threshold solves it: one extraction more
    assert_eq!(r.extract_count, plain.extract_count + 1);
    let cores = &r.attempts[plain.attempts.len()..];
    assert!(
        cores.iter().all(|a| a.db == NARROW && a.fov_deg < 10.0),
        "{cores:?}"
    );
}

/// A calibrated camera makes the FOV known: the tier covering it, once per threshold
#[test]
fn the_pool_takes_it_with_a_known_fov_too() {
    let mut o = SolveOptions::new(FOV);
    o.camera = Some(CameraParams::from_horizontal_fov(FOV as f64, W, H).unwrap());
    let r = pool().solve_auto(&frame(), &o, &[]).unwrap();
    assert!(
        matches!(r.outcome.status, SolveStatus::Ok) && r.outcome.extraction_retried,
        "{:?}",
        r.attempts
    );
    assert_eq!(r.db.as_deref(), Some(NARROW));
    assert_near(r.outcome.solution.unwrap(), 0.05);
}

/// The caller's own FOV (`strict_fov`) keeps the whole solve on the tier covering it, so the
/// frame reaches the fallback after that tier's attempts rather than after every tier's sweep
#[test]
fn a_stated_fov_reaches_the_star_cores_sooner() {
    let swept = pool()
        .solve_auto(&frame(), &SolveOptions::new(FOV), &[])
        .unwrap();
    let mut o = SolveOptions::new(FOV);
    o.strict_fov = true;
    let r = pool().solve_auto(&frame(), &o, &[]).unwrap();
    assert!(
        matches!(r.outcome.status, SolveStatus::Ok) && r.outcome.extraction_retried,
        "{:?}",
        r.attempts
    );
    assert_eq!(r.db.as_deref(), Some(NARROW));
    assert_near(r.outcome.solution.unwrap(), 0.05);
    assert!(
        r.attempts
            .iter()
            .all(|a| a.db == NARROW && a.fov_deg == FOV),
        "{:?}",
        r.attempts
    );
    assert!(
        r.attempts.len() < swept.attempts.len(),
        "{} of {}",
        r.attempts.len(),
        swept.attempts.len()
    );
}

#[test]
fn custom_extraction_and_tracking_never_take_it() {
    // the phone profile's own threshold, spelled out: a custom extraction is never retried
    let mut o = SolveOptions::new(FOV);
    o.extraction = ExtractionProfile::Custom(ExtractionOptions::Ccl {
        sigma_threshold: 10.0,
        max_centroids: 100,
    });
    let out = solver().solve(&frame(), &o).unwrap();
    assert!(!matches!(out.status, SolveStatus::Ok), "{:?}", out.status);

    // tracking, with the true attitude as its hint
    let mut o = SolveOptions::new(FOV);
    o.attitude_hint = Some(test_support::wxyz(&synth::look_at(RA, DEC, 15.0)));
    let out = solver().solve(&frame(), &o).unwrap();
    assert!(!matches!(out.status, SolveStatus::Ok), "{:?}", out.status);
    assert!(!out.extraction_retried);
}

/// When the star cores do not solve either, the failure is the frame's own: the single solve
/// returns the regular profile's outcome (its centroids, not the cores), and the ladder adds the
/// fallback's attempts after its own, which stay as they were
#[test]
fn a_failed_retry_keeps_the_original_failure() {
    let (plain, r) = (
        solver()
            .solve(&unknown_frame(), &without_retry(FOV))
            .unwrap(),
        solver()
            .solve(&unknown_frame(), &SolveOptions::new(FOV))
            .unwrap(),
    );
    assert!(!matches!(r.status, SolveStatus::Ok), "{:?}", r.status);
    assert_eq!(r.status, plain.status);
    assert_eq!(centroids(&r), centroids(&plain));

    let route = |a: &[FovAttempt]| -> Vec<(f32, SolveStatus)> {
        a.iter().map(|a| (a.fov_deg, a.status)).collect()
    };
    let ladder = |o: &SolveOptions| {
        solver()
            .solve_with_fov_presets(&unknown_frame(), o, &presets())
            .unwrap()
    };
    let ((plain, plain_attempts), (r, attempts)) =
        (ladder(&without_retry(FOV)), ladder(&SolveOptions::new(FOV)));
    assert!(!matches!(r.status, SolveStatus::Ok), "{attempts:?}");
    assert_eq!(r.status, plain.status);
    assert!(!r.extraction_retried);
    assert_eq!(centroids(&r), centroids(&plain));
    assert!(attempts.len() > plain_attempts.len(), "{attempts:?}");
    assert_eq!(
        route(&attempts[..plain_attempts.len()]),
        route(&plain_attempts)
    );
}

/// The pool's failure is its own too: the attempts without the fallback, then the fallback's,
/// and every extraction it made counted
#[test]
fn the_pool_keeps_its_own_failure() {
    let plain = pool()
        .solve_auto(&unknown_frame(), &without_retry(FOV), &[])
        .unwrap();
    let r = pool()
        .solve_auto(&unknown_frame(), &SolveOptions::new(FOV), &[])
        .unwrap();
    assert!(!matches!(r.outcome.status, SolveStatus::Ok) && r.db.is_none());
    assert_eq!(r.outcome.status, plain.outcome.status);
    assert!(!r.outcome.extraction_retried);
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
    assert!(r.extract_count > plain.extract_count);
}
