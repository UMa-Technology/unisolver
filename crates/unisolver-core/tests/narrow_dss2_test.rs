//! Narrow engine on two real 0.18° frames (DSS2 crops, `testdata/narrow`): the centroids
//! unisolver extracts from them and the catalog stars the engine's searches around them read
//! from the narrow package. A hint 1° off, with the field outside its search circle, must be
//! refused or solved right, never solved somewhere else; correct hints, even on a field with
//! only eight catalog stars, still solve.
use std::path::PathBuf;
use std::time::{Duration, Instant};
use unisolver_core::narrow::{NarrowEngine, NarrowMode, NarrowRequest};
use unisolver_core::{CentroidOut, SolveStatus};
use unisolver_starmatch::catalog::{angular_separation_deg, CatalogStar, MemoryCatalog};

const W: u32 = 576;
const H: u32 = 432;
/// 1.125″/px over 576 px
const FOV: f64 = 0.18000099427736402;

struct Field {
    centroids: Vec<CentroidOut>,
    stars: Vec<CatalogStar>,
}

/// Reads a fixture; a missing one fails the test (the files are part of the repository)
fn field(name: &str) -> Field {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/narrow")
        .join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let (mut centroids, mut stars) = (Vec::new(), Vec::new());
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let v: Vec<&str> = line.split_whitespace().collect();
        let num = |i: usize| v[i].parse::<f64>().unwrap();
        match v[0] {
            "c" => centroids.push(CentroidOut {
                x: num(1),
                y: num(2),
                mass: Some(num(3) as f32),
                elongation: None,
            }),
            "s" => stars.push(CatalogStar {
                ra: num(1),
                dec: num(2),
                mag: num(3) as f32,
            }),
            other => panic!("{}: unknown record {other}", path.display()),
        }
    }
    assert_eq!(centroids.len(), 100, "{name}");
    Field { centroids, stars }
}

/// The engine over the fixture's stars, with a blind index of them for the fallback
fn engine(f: &Field) -> NarrowEngine {
    let sky = MemoryCatalog::new(f.stars.clone());
    let params = unisolver_starmatch::blind::BlindParams {
        min_scale_arcsec_px: 1.0,
        max_scale_arcsec_px: 1.3,
        ..Default::default()
    };
    let index = unisolver_starmatch::blind::BlindIndex::build(&sky, &params);
    NarrowEngine::from_parts("dss2", index, Box::new(sky)).unwrap()
}

/// Hinted solve as a pool runs it for `pointing_hint` with `fov_deg`, `strict_fov` and ±10%
fn solve(e: &NarrowEngine, f: &Field, ra: f64, dec: f64) -> unisolver_core::narrow::NarrowOutcome {
    let req = NarrowRequest {
        mode: NarrowMode::Hinted {
            ra_deg: ra,
            dec_deg: dec,
            radius_deg: FOV,
            fov_deg: FOV,
            fov_tolerance: 0.1,
        },
        deadline: Some(Instant::now() + Duration::from_secs(5)),
    };
    e.solve(&f.centroids, W, H, &req)
}

/// Reference centre of the crop (from the cutout's own WCS), RA, Dec degrees
const R305_D40: (f64, f64) = (304.99979602834986, 40.00015625081282);
const R187_D12: (f64, f64) = (187.69984001687286, 12.400156250944757);

fn off_arcsec(sol: (f64, f64), truth: (f64, f64)) -> f64 {
    angular_separation_deg(sol.0, sol.1, truth.0, truth.1) * 3600.0
}

/// The reported false solve: pointing at Dec +41° (the field is at +40°, outside the 0.18°
/// circle) gave Ok, 10 matches, prob 2.8e-9, the centre 1.04° off with the parity flipped
#[test]
fn a_hint_a_degree_off_is_refused_or_solved_right() {
    let f = field("dss2_r305_d+40.txt");
    let e = engine(&f);
    let out = solve(&e, &f, 305.0, 41.0);
    if let Some(sol) = &out.solution {
        let off = off_arcsec((sol.ra_deg, sol.dec_deg), R305_D40);
        assert!(
            off < 10.0,
            "solved {off:.0}″ from the field: ({}, {}), {} matches, prob {:.1e}",
            sol.ra_deg,
            sol.dec_deg,
            sol.num_matches,
            sol.prob
        );
    } else {
        assert!(!matches!(out.status, SolveStatus::Ok));
    }
}

#[test]
fn the_same_frame_solves_with_a_close_hint() {
    let f = field("dss2_r305_d+40.txt");
    let e = engine(&f);
    let out = solve(&e, &f, 305.0, 40.0 + FOV / 4.0);
    assert!(matches!(out.status, SolveStatus::Ok), "{:?}", out.status);
    let sol = out.solution.unwrap();
    assert!(off_arcsec((sol.ra_deg, sol.dec_deg), R305_D40) < 2.0);
    assert!(sol.num_matches >= 40, "{} matches", sol.num_matches);
}

/// A sparse field: nine catalog stars in the frame, eight of them matched
#[test]
fn a_field_with_eight_catalog_stars_solves_with_a_close_hint() {
    let f = field("dss2_r187.7_d+12.4.txt");
    let e = engine(&f);
    let out = solve(&e, &f, 187.7, 12.4 + FOV / 4.0);
    assert!(matches!(out.status, SolveStatus::Ok), "{:?}", out.status);
    let sol = out.solution.unwrap();
    assert!(off_arcsec((sol.ra_deg, sol.dec_deg), R187_D12) < 2.0);
    assert_eq!(sol.num_matches, 8);
}
