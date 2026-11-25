//! Lens fit for wide frames bent too far for `lens`: grown outward from a solved centre.
//!
//! The meteor camera behind `center` bends its edges by about 9% at 640 px from the centre and
//! puts its corners near 47° off axis (86° across, against the 68° a pinhole of its centre
//! gives): Betelgeuse lands 55 px inside where the pinhole puts it. `lens` fits a lens to the
//! stars a solve matched, but a pinhole solve of such a frame matches true stars only near the
//! centre (and chance pairs further out), and k1 alone cannot reach the corners of a barrel
//! this strong without folding back. So the lens is grown instead: starting from the centre's
//! solve, the catalog is projected through the current lens, each star paired with the
//! detection within [`GATE_PX`] of it inside a radius that grows by [`STEP_PX`] at a time, and
//! the attitude, focal length, k1 and k2 refitted to the pairs. Each step reaches stars the last
//! lens placed well enough. On three frames of that camera it paired 480–625 stars out to
//! 1000 px at about 1 px rms, with the same lens each time (k3 folded back before the corners,
//! so it is left out).
use crate::camera::{CameraParams, DistortionParams};
use crate::outcome::SolvedGeometry;
use tetra3::{Centroid, SolverDatabase};

/// The first radius (pixels) the growth pairs within: a pinhole of the centre places stars
/// there to a few pixels
const START_PX: f64 = 400.0;
/// Growth per step (pixels)
const STEP_PX: f64 = 100.0;
/// Pairing radius (pixels) around a star's projected position
const GATE_PX: f64 = 6.0;
/// Pair-and-fit rounds per radius
const ROUNDS_PER_STEP: usize = 3;
/// Once the radius covers the frame: rounds under a gate of [`FINAL_GATE_PX`]
const FINAL_ROUNDS: usize = 2;
/// The final gate (pixels): the grown lens places stars to about a pixel
const FINAL_GATE_PX: f64 = 3.0;
/// Damped Gauss–Newton iterations per fit
const FIT_ITERATIONS: usize = 30;
/// Residuals beyond this (pixels) weigh less (Huber), as a chance pairing would
const HUBER_PX: f64 = 1.5;
/// How k2 starts, one growth each. Near the centre the r⁵ term is not pinned down: fitted
/// freely there it swung between 0.10 and −0.005 on one frame of the meteor camera and sent
/// the growth astray, since 700 px out a k2 that far off misplaces stars by more than the gate.
/// So besides a growth with k2 free throughout, k2 is held at `c·k1²` until [`K2_FREE_PX`], for
/// shapes natural barrels span (a pinhole bent toward an orthographic lens has c = 1.5; the
/// meteor camera's lens 0.9). The growth that pairs most wins.
const K2_TIES: [Option<f64>; 3] = [None, Some(0.75), Some(1.5)];
/// Radius (pixels) from which a tied k2 is fitted freely
const K2_FREE_PX: f64 = 650.0;
/// Fewer pairs do not pin the lens down
const MIN_PAIRS: usize = 30;
/// A grown lens is kept only when its pairs fit to this rms (pixels)
const MAX_RMS_PX: f64 = 2.5;
/// Radii are measured in units of this many pixels in the fit (well-conditioned coefficients)
const UNIT_PX: f64 = 1000.0;
/// Catalog stars considered, brightest first
const MAX_STARS: usize = 1500;

/// The grown lens: a camera for the frame and the stars it paired
pub(crate) struct Grown {
    pub camera: CameraParams,
    pub pairs: usize,
}

/// Camera-frame direction of a catalog star, built from where the pinhole `g` puts it
struct Star {
    v: [f64; 3],
}

/// Parameters: a small rotation (three angles), the focal length, k1 and k2 (per [`UNIT_PX`])
type Params = [f64; 6];

fn rotate(p: &Params, v: &[f64; 3]) -> [f64; 3] {
    let (sa, ca) = p[0].sin_cos();
    let (sb, cb) = p[1].sin_cos();
    let (sc, cc) = p[2].sin_cos();
    // Rz(c) · Ry(b) · Rx(a)
    let x1 = [v[0], ca * v[1] - sa * v[2], sa * v[1] + ca * v[2]];
    let x2 = [cb * x1[0] + sb * x1[2], x1[1], -sb * x1[0] + cb * x1[2]];
    [cc * x2[0] - sc * x2[1], sc * x2[0] + cc * x2[1], x2[2]]
}

/// Where the lens `p` puts a star, as an offset (pixels) from the principal point; None
/// behind or beside the camera
fn project(p: &Params, s: &Star) -> Option<(f64, f64)> {
    let x = rotate(p, &s.v);
    if x[2] < 0.05 {
        return None;
    }
    let (xu, yu) = (p[3] * x[0] / x[2], p[3] * x[1] / x[2]);
    let r2 = (xu * xu + yu * yu) / (UNIT_PX * UNIT_PX);
    let k = 1.0 + p[4] * r2 + p[5] * r2 * r2;
    Some((xu * k, yu * k))
}

/// Detections bucketed on a grid, for the nearest one within the gate
struct Grid {
    cell: f64,
    cols: usize,
    rows: usize,
    buckets: Vec<Vec<(f64, f64)>>,
    origin: (f64, f64),
}

impl Grid {
    fn new(points: &[(f64, f64)], half_w: f64, half_h: f64) -> Self {
        let cell = GATE_PX * 2.0;
        let cols = ((2.0 * half_w) / cell).ceil() as usize + 1;
        let rows = ((2.0 * half_h) / cell).ceil() as usize + 1;
        let mut buckets = vec![Vec::new(); cols * rows];
        let origin = (-half_w, -half_h);
        let mut g = Self {
            cell,
            cols,
            rows,
            buckets: Vec::new(),
            origin,
        };
        for &p in points {
            if let Some(i) = g.index(p) {
                buckets[i].push(p);
            }
        }
        g.buckets = buckets;
        g
    }

    fn index(&self, (x, y): (f64, f64)) -> Option<usize> {
        let c = ((x - self.origin.0) / self.cell).floor();
        let r = ((y - self.origin.1) / self.cell).floor();
        (c >= 0.0 && r >= 0.0 && (c as usize) < self.cols && (r as usize) < self.rows)
            .then(|| r as usize * self.cols + c as usize)
    }

    fn nearest(&self, (x, y): (f64, f64), gate: f64) -> Option<(f64, f64)> {
        let c = ((x - self.origin.0) / self.cell).floor() as i64;
        let r = ((y - self.origin.1) / self.cell).floor() as i64;
        let mut best: Option<((f64, f64), f64)> = None;
        for rr in r - 1..=r + 1 {
            for cc in c - 1..=c + 1 {
                if rr < 0 || cc < 0 || rr as usize >= self.rows || cc as usize >= self.cols {
                    continue;
                }
                for &p in &self.buckets[rr as usize * self.cols + cc as usize] {
                    let d = (p.0 - x).hypot(p.1 - y);
                    if d <= gate && best.is_none_or(|(_, bd)| d < bd) {
                        best = Some((p, d));
                    }
                }
            }
        }
        best.map(|(p, _)| p)
    }
}

/// Pairs each star the lens `p` puts inside `radius` (and inside the frame) with its nearest
/// detection within the gate
fn pair(
    p: &Params,
    stars: &[Star],
    grid: &Grid,
    radius: f64,
    gate: f64,
    half: (f64, f64),
) -> Vec<(usize, (f64, f64))> {
    stars
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let q = project(p, s)?;
            let inside = q.0.hypot(q.1) < radius && q.0.abs() < half.0 && q.1.abs() < half.1;
            inside
                .then(|| grid.nearest(q, gate).map(|d| (i, d)))
                .flatten()
        })
        .collect()
}

/// Residuals (x then y per pair) of the lens `p`; None when a star falls behind the camera
fn residuals(p: &Params, stars: &[Star], pairs: &[(usize, (f64, f64))]) -> Option<Vec<f64>> {
    let mut r = Vec::with_capacity(pairs.len() * 2);
    for (i, d) in pairs {
        let q = project(p, &stars[*i])?;
        r.push(q.0 - d.0);
        r.push(q.1 - d.1);
    }
    Some(r)
}

/// Robust damped Gauss–Newton (Huber weights) on the pairs, from `p`. With `tie = Some(c)`
/// k2 is not fitted but held at `c·k1²`.
fn fit(p: Params, stars: &[Star], pairs: &[(usize, (f64, f64))], tie: Option<f64>) -> Params {
    let tied = |mut q: Params| {
        if let Some(c) = tie {
            q[5] = c * q[4] * q[4];
        }
        q
    };
    let free = if tie.is_some() { 5 } else { 6 };
    let mut p = tied(p);
    const STEPS: Params = [1e-6, 1e-6, 1e-6, 1e-3, 1e-6, 1e-6];
    let mut lambda = 1e-3;
    for _ in 0..FIT_ITERATIONS {
        let Some(r0) = residuals(&p, stars, pairs) else {
            break;
        };
        let w: Vec<f64> = r0
            .chunks(2)
            .flat_map(|e| {
                let d = e[0].hypot(e[1]);
                let w = if d <= HUBER_PX { 1.0 } else { HUBER_PX / d };
                [w, w]
            })
            .collect();
        let cost = |r: &[f64]| -> f64 { r.iter().zip(&w).map(|(e, w)| w * e * e).sum() };
        // Numeric Jacobian, column by column
        let mut jac: Vec<Vec<f64>> = Vec::with_capacity(6);
        for (k, h) in STEPS.iter().enumerate().take(free) {
            let mut q = p;
            q[k] += h;
            let Some(r1) = residuals(&tied(q), stars, pairs) else {
                return p;
            };
            jac.push(r1.iter().zip(&r0).map(|(a, b)| (a - b) / h).collect());
        }
        let mut normal = vec![vec![0.0; free]; free];
        let mut grad = vec![0.0; free];
        for i in 0..free {
            for j in 0..free {
                normal[i][j] = (0..r0.len()).map(|n| w[n] * jac[i][n] * jac[j][n]).sum();
            }
            grad[i] = (0..r0.len()).map(|n| w[n] * jac[i][n] * r0[n]).sum();
        }
        let before = cost(&r0);
        let mut improved = false;
        for _ in 0..8 {
            let mut damped = normal.clone();
            for (i, row) in damped.iter_mut().enumerate() {
                row[i] += lambda * normal[i][i].max(1e-12);
            }
            let Some(inv) = crate::lens::invert(&damped) else {
                lambda *= 10.0;
                continue;
            };
            let mut q = p;
            for i in 0..free {
                q[i] -= (0..free).map(|j| inv[i][j] * grad[j]).sum::<f64>();
            }
            let q = tied(q);
            match residuals(&q, stars, pairs) {
                Some(r1) if cost(&r1) < before => {
                    p = q;
                    lambda = (lambda * 0.3).max(1e-9);
                    improved = true;
                    break;
                }
                _ => lambda *= 10.0,
            }
        }
        if !improved {
            break;
        }
    }
    p
}

/// Whether the radial map keeps rising (a slope of at least 0.2) out to where it reaches the
/// frame's corner, `corner` pixels from the principal point; false when it never reaches it
fn reaches_corner(k1: f64, k2: f64, corner: f64) -> bool {
    let mut r: f64 = 0.0;
    while r < corner * 4.0 {
        let x2 = (r / UNIT_PX).powi(2);
        if 1.0 + 3.0 * k1 * x2 + 5.0 * k2 * x2 * x2 < 0.2 {
            return false;
        }
        if r * (1.0 + k1 * x2 + k2 * x2 * x2) >= corner {
            return true;
        }
        r += 4.0;
    }
    false
}

/// Grows a lens from the solved centre `g` (a pinhole solve of the whole frame whose centre is
/// right) over `all` the frame's detections (centre origin). None when too few stars pair up,
/// they fit poorly, or the lens does not reach the corners.
pub(crate) fn grow(
    db: &SolverDatabase,
    g: &SolvedGeometry,
    all: &[Centroid],
    w: u32,
    h: u32,
) -> Option<Grown> {
    let cam = &g.wcs.camera;
    if !matches!(cam.distortion, DistortionParams::None) {
        return None;
    }
    let (cx, cy) = cam.principal_point;
    let f0 = cam.focal_length_px;
    let half = (w as f64 / 2.0, h as f64 / 2.0);
    let corner = half.0.hypot(half.1);
    // Catalog stars within the frame's reach: a lens bending its corners to 1.5× the pinhole's
    // angle off axis still lies inside
    let reach_deg = ((corner / f0).atan() * 1.5).to_degrees().min(85.0);
    let catalog = db.star_catalog.stars();
    let mut idx = db.star_catalog.query_indices(
        g.ra_deg.to_radians() as f32,
        g.dec_deg.to_radians() as f32,
        reach_deg.to_radians() as f32,
    );
    idx.sort_by(|a, b| catalog[*a].mag.total_cmp(&catalog[*b].mag));
    idx.truncate(MAX_STARS);
    // Directions in the camera frame of `g`, from where its pinhole puts each star
    let stars: Vec<Star> = idx
        .iter()
        .filter_map(|&i| {
            let s = &catalog[i];
            let (x, y) = g.wcs.world_to_pixel(
                (s.ra_rad as f64).to_degrees(),
                (s.dec_rad as f64).to_degrees(),
            )?;
            let v = [x - cx, y - cy, f0];
            let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            Some(Star {
                v: [v[0] / n, v[1] / n, v[2] / n],
            })
        })
        .collect();
    // Detections as offsets from the principal point
    let points: Vec<(f64, f64)> = all
        .iter()
        .map(|c| {
            let (x, y) = crate::coords::center_to_topleft(c.x as f64, c.y as f64, w, h);
            (x - cx, y - cy)
        })
        .collect();
    let grid = Grid::new(&points, half.0 + GATE_PX, half.1 + GATE_PX);

    K2_TIES
        .iter()
        .filter_map(|&tie| {
            grow_from(
                tie,
                f0,
                &stars,
                &grid,
                half,
                corner,
                cx,
                cy,
                cam.parity_flip,
            )
        })
        .max_by_key(|g| g.pairs)
}

/// One growth (see the module docs), k2 starting as `tie` says ([`K2_TIES`])
#[allow(clippy::too_many_arguments)]
fn grow_from(
    tie: Option<f64>,
    f0: f64,
    stars: &[Star],
    grid: &Grid,
    half: (f64, f64),
    corner: f64,
    cx: f64,
    cy: f64,
    parity_flip: bool,
) -> Option<Grown> {
    let mut p: Params = [0.0, 0.0, 0.0, f0, 0.0, 0.0];
    let mut radius = START_PX;
    let mut pairs = Vec::new();
    loop {
        for _ in 0..ROUNDS_PER_STEP {
            pairs = pair(&p, stars, grid, radius, GATE_PX, half);
            let tie = tie.filter(|_| radius < K2_FREE_PX);
            if pairs.len() < 8 {
                return None;
            }
            p = fit(p, stars, &pairs, tie);
        }
        if radius > corner {
            break;
        }
        radius += STEP_PX;
    }
    for _ in 0..FINAL_ROUNDS {
        pairs = pair(&p, stars, grid, radius, FINAL_GATE_PX, half);
        if pairs.len() < MIN_PAIRS {
            return None;
        }
        p = fit(p, stars, &pairs, None);
    }
    let r = residuals(&p, stars, &pairs)?;
    let rms = (r.iter().map(|e| e * e).sum::<f64>() / pairs.len() as f64).sqrt();
    let (k1, k2) = (p[4], p[5]);
    let ok = pairs.len() >= MIN_PAIRS
        && rms <= MAX_RMS_PX
        && p.iter().all(|v| v.is_finite())
        && p[3] > 0.0
        && reaches_corner(k1, k2, corner);
    ok.then(|| Grown {
        camera: CameraParams {
            focal_length_px: p[3],
            principal_point: (cx, cy),
            parity_flip,
            distortion: DistortionParams::Radial {
                k1: k1 / UNIT_PX.powi(2),
                k2: k2 / UNIT_PX.powi(4),
                k3: 0.0,
                p1: 0.0,
                p2: 0.0,
                center: None,
            },
        },
        pairs: pairs.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The meteor camera's lens reaches its corners; k1 alone of that strength folds back first
    #[test]
    fn strong_barrel_reaches_the_corner_only_with_k2() {
        let corner = 960f64.hypot(540.0);
        assert!(reaches_corner(-0.269, 0.0636, corner));
        assert!(!reaches_corner(-0.269, 0.0, corner));
        assert!(reaches_corner(0.0, 0.0, corner));
    }

    /// The fit recovers a known lens from noiseless pairs
    #[test]
    fn fit_recovers_a_lens() {
        let truth: Params = [0.001, -0.002, 0.003, 1436.0, -0.27, 0.064];
        let mut stars = Vec::new();
        for i in 0..20 {
            for j in 0..12 {
                let (x, y) = (-900.0 + i as f64 * 95.0, -500.0 + j as f64 * 90.0);
                let v = [x, y, 1400.0];
                let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
                stars.push(Star {
                    v: [v[0] / n, v[1] / n, v[2] / n],
                });
            }
        }
        let pairs: Vec<(usize, (f64, f64))> = stars
            .iter()
            .enumerate()
            .map(|(i, s)| (i, project(&truth, s).unwrap()))
            .collect();
        let p = fit([0.0, 0.0, 0.0, 1400.0, 0.0, 0.0], &stars, &pairs, None);
        let p = fit(p, &stars, &pairs, None);
        for (a, b) in p.iter().zip(&truth) {
            assert!((a - b).abs() < 1e-3 * b.abs().max(1.0), "{p:?}");
        }
    }
}
