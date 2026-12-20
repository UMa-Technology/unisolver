//! Private-image check of the sky mask: a frame that solves on its own and also solves
//! once masked must land on the same centre. Reads UNISOLVER_LOCAL_IMAGES (a directory of
//! images) and UNISOLVER_W_DB (a wide-field database); prints skipped when either is absent.
//! With both set it fails when an image cannot be read or no image solves both ways.
#![cfg(feature = "imageio")]
use unisolver_core::imageio::load_image;
use unisolver_core::*;

/// Angular distance between two (ra, dec) centres, degrees
fn sep_deg(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (ra1, d1, ra2, d2) = (
        a.0.to_radians(),
        a.1.to_radians(),
        b.0.to_radians(),
        b.1.to_radians(),
    );
    let h =
        ((d1 - d2) / 2.0).sin().powi(2) + d1.cos() * d2.cos() * ((ra1 - ra2) / 2.0).sin().powi(2);
    (2.0 * h.sqrt().asin()).to_degrees()
}

#[test]
fn masked_frames_keep_their_centre() {
    let (Some(dir), Some(db)) = (
        std::env::var_os("UNISOLVER_LOCAL_IMAGES"),
        std::env::var_os("UNISOLVER_W_DB"),
    ) else {
        eprintln!("skipped: UNISOLVER_LOCAL_IMAGES / UNISOLVER_W_DB not set");
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let solver = Solver::from_file(db.to_str().unwrap()).unwrap();
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension().and_then(|x| x.to_str()).is_some_and(|x| {
                matches!(
                    x.to_lowercase().as_str(),
                    "jpg" | "jpeg" | "png" | "fit" | "fits" | "xisf"
                )
            })
        })
        .collect();
    files.sort();
    let (mut compared, mut worst, mut unreadable) = (0, 0.0f64, Vec::new());
    for path in &files {
        let (frame, meta) = match load_image(path.to_str().unwrap()) {
            Ok(loaded) => loaded,
            Err(e) => {
                unreadable.push(format!("{}: {e}", path.display()));
                continue;
            }
        };
        let presets = presets_with_hints(&meta, frame.width, frame.height);
        // the fallback stays off: both sides are plain solves
        let mut base = SolveOptions::new(70.0);
        base.extraction = unisolver_core::imageio::suggested_profile(&meta);
        base.timeout_ms = Some(4_000);
        base.sky_mask = false;
        let centre = |f: &Frame| {
            let (out, _) = solver.solve_with_fov_presets(f, &base, &presets).unwrap();
            out.solution.map(|s| (s.ra_deg, s.dec_deg))
        };
        let plain = centre(&frame);
        let masked = centre(&test_support::sky_masked_frame(&frame).unwrap());
        eprintln!("{}: plain {plain:?} masked {masked:?}", path.display());
        if let (Some(a), Some(b)) = (plain, masked) {
            let d = sep_deg(a, b);
            compared += 1;
            worst = worst.max(d);
            assert!(d <= 0.2, "{}: centres differ by {d:.3}°", path.display());
        }
    }
    eprintln!(
        "{} images, {compared} compared, worst {worst:.3}°",
        files.len()
    );
    assert!(
        unreadable.is_empty(),
        "unreadable:\n{}",
        unreadable.join("\n")
    );
    assert!(
        compared > 0,
        "no image of {} solved both plain and masked",
        dir.display()
    );
}
