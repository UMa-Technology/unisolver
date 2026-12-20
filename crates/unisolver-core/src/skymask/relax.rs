//! The relaxation that continues the sky's block backgrounds over the foreground (see
//! [`relaxed_field`]): Gauss–Seidel sweeps carried by multigrid W-cycles.
use super::SkyMask;

/// The relaxation stops once a cycle changes no block by this share of the noise (or of one
/// output step, when the noise is below it, so never at 0): a cycle's change is about what is
/// left to converge, a tenth of the noise is well under the noise the fill adds ... The change
/// bounds what is left as long as each cycle at least halves the error (a cycle that leaves ρ
/// of it leaves about the change × ρ / (1 − ρ)); the harmonic-ramp test stops 0.012 from the
/// answer at a tolerance of 0.1.
const RELAX_TOLERANCE: f32 = 0.1;
/// ... or after this many cycles. Real frames (phone photos with a lit foreground over half the
/// frame, a wide camera's ring of buildings) stop after 3 to 7, within a tenth of the sky noise
/// of the converged field.
pub(super) const RELAX_CYCLES: usize = 10;
/// Coarser grids are made until the longer side has this many cells or fewer ...
const RELAX_COARSEST: usize = 4;
/// ... and a cycle runs this many Gauss–Seidel sweeps on the smallest: enough to solve it, not
/// only smooth it, as 32 sweeps carry a change across 4 cells many times over, and they cost
/// nothing on 16 cells. (The coarsening also stops early when the grid above would have no
/// free cell left.)
const RELAX_COARSEST_SWEEPS: usize = 32;

/// A free cell of a relaxation grid: its index, its 4 neighbours (a missing one points one past
/// the grid, at a value that stays 0), and one over the number of neighbours it has
#[derive(Clone, Copy)]
struct Cell {
    at: u32,
    near: [u32; 4],
    inv: f32,
}

/// How a free cell exchanges with the grid above: the cell above it, which gathers its residual,
/// and the four cells around its centre there, whose correction it takes bilinearly (`fx`, `fy`:
/// the weights of the right and the lower ones)
#[derive(Clone, Copy)]
struct Link {
    parent: u32,
    taps: [u32; 4],
    fx: f32,
    fy: f32,
}

/// One level of the relaxation's multigrid. Its free cells come with an even x + y first, then
/// odd, so a sweep updates each half from the other (no cell waits on the one before it); the
/// held cells keep their value.
struct Grid {
    cols: usize,
    rows: usize,
    held: Vec<bool>,
    cells: Vec<Cell>,
    links: Vec<Link>,
}

impl Grid {
    fn new(cols: usize, rows: usize, held: Vec<bool>) -> Grid {
        let past = (cols * rows) as u32;
        let (up_cols, up_rows) = (cols.div_ceil(2), rows.div_ceil(2));
        // A cell's centre on the grid above: the cells around it and the weight of the far one
        let taps = |n: usize, up: usize| -> Vec<(usize, usize, f32)> {
            (0..n)
                .map(|p| {
                    let t = ((p as f32 + 0.5) / 2.0 - 0.5).clamp(0.0, (up - 1) as f32);
                    let i0 = t as usize;
                    (i0, (i0 + 1).min(up - 1), t - i0 as f32)
                })
                .collect()
        };
        let (across, down) = (taps(cols, up_cols), taps(rows, up_rows));
        let mut halves: [(Vec<Cell>, Vec<Link>); 2] = Default::default();
        for r in 0..rows {
            for c in (0..cols).filter(|&c| !held[r * cols + c]) {
                let i = r * cols + c;
                let near = [
                    (c + 1 < cols).then(|| i + 1),
                    (r > 0).then(|| i - cols),
                    (r + 1 < rows).then(|| i + cols),
                    (c > 0).then(|| i - 1),
                ];
                let ((c0, c1, fx), (r0, r1, fy)) = (across[c], down[r]);
                let (cells, links) = &mut halves[(r + c) % 2];
                cells.push(Cell {
                    at: i as u32,
                    near: near.map(|j| j.map_or(past, |j| j as u32)),
                    inv: 1.0 / near.iter().flatten().count() as f32,
                });
                links.push(Link {
                    parent: ((r / 2) * up_cols + c / 2) as u32,
                    taps: [
                        r0 * up_cols + c0,
                        r0 * up_cols + c1,
                        r1 * up_cols + c0,
                        r1 * up_cols + c1,
                    ]
                    .map(|j| j as u32),
                    fx,
                    fy,
                });
            }
        }
        let [(mut cells, mut links), (odd_cells, odd_links)] = halves;
        cells.extend(odd_cells);
        links.extend(odd_links);
        Grid {
            cols,
            rows,
            held,
            cells,
            links,
        }
    }

    /// The grid above: 2×2 cells merged. A merged cell over any held cell is held, its
    /// correction 0 as at the sky, so every level stays anchored to the sky. The grids above
    /// then see the sky reach up to a cell further than it does; the fine sweeps settle the
    /// cells next to it, and the harmonic-ramp test checks that the cycles still converge to
    /// the fine grid's answer.
    fn coarser(&self) -> Grid {
        let (cols, rows) = (self.cols.div_ceil(2), self.rows.div_ceil(2));
        let mut held = vec![false; cols * rows];
        for (r, line) in self.held.chunks_exact(self.cols).enumerate() {
            for (c, _) in line.iter().enumerate().filter(|(_, &h)| h) {
                held[(r / 2) * cols + c / 2] = true;
            }
        }
        Grid::new(cols, rows, held)
    }

    /// `sweeps` Gauss–Seidel sweeps of `u` towards (mean of the neighbours) − `f`
    fn smooth(&self, u: &mut [f32], f: &[f32], sweeps: usize) {
        for _ in 0..sweeps {
            for &Cell { at, near, inv } in &self.cells {
                let [a, b, c, d] = near.map(|j| u[j as usize]);
                u[at as usize] = (a + b + c + d) * inv - f[at as usize];
            }
        }
    }

    /// Adds the residual of every free cell to the cell above it (in `up`). The sum, not the
    /// mean: a sweep solves (mean of the neighbours) − u = f, which is a quarter of the cell
    /// spacing squared times the Laplacian, and the spacing doubles on the grid above, so its
    /// right-hand side is 4 × the mean of the 4 residuals under it.
    fn restrict(&self, u: &[f32], f: &[f32], up: &mut [f32]) {
        for (&Cell { at, near, inv }, link) in self.cells.iter().zip(&self.links) {
            let [a, b, c, d] = near.map(|j| u[j as usize]);
            let i = at as usize;
            up[link.parent as usize] += f[i] - ((a + b + c + d) * inv - u[i]);
        }
    }

    /// Adds to every free cell the correction `e` of the grid above, interpolated at its centre
    fn correct(&self, u: &mut [f32], e: &[f32]) {
        for (cell, link) in self.cells.iter().zip(&self.links) {
            let [a, b, c, d] = link.taps.map(|j| e[j as usize]);
            let (top, bottom) = (a + (b - a) * link.fx, c + (d - c) * link.fx);
            u[cell.at as usize] += top + (bottom - top) * link.fy;
        }
    }
}

/// One W-cycle on `grids[0]`: a sweep, the residual's correction from the grids above (each
/// solved by two cycles of its own), a sweep. `work` holds a correction and a right-hand side
/// for each grid above, one past the grid each.
fn w_cycle(grids: &[Grid], u: &mut [f32], f: &[f32], work: &mut [(Vec<f32>, Vec<f32>)]) {
    let [grid, rest @ ..] = grids else {
        return;
    };
    // This level's correction and right-hand side are lent out together with the rest of
    // `work`, which the grids above use while they are; no work left means the smallest grid
    let Some(((e, r), above)) = work.split_first_mut() else {
        grid.smooth(u, f, RELAX_COARSEST_SWEEPS);
        return;
    };
    grid.smooth(u, f, 1);
    e.fill(0.0);
    r.fill(0.0);
    grid.restrict(u, f, r);
    for _ in 0..2 {
        w_cycle(rest, e, r, above);
    }
    grid.correct(u, e);
    grid.smooth(u, f, 1);
}

/// Block backgrounds with the foreground blocks continued from the sky: sky blocks keep their
/// own value, every other block relaxes to the mean of its 4 neighbours, so the foreground gets
/// a smooth surface that meets the sky at its edge. Each block starts from the nearest sky
/// block's value; plain sweeps would then spread the sky inward about a block per sweep, so
/// multigrid cycles over 2×-coarsened grids carry it across the foreground instead, and a few
/// cycles converge. Also returns the cycles run (none without sky or foreground).
pub(super) fn relaxed_field(mask: &SkyMask) -> (Vec<f32>, usize) {
    let (cols, rows) = (mask.cols, mask.rows);
    let sky = |c: usize, r: usize| mask.sky[r * cols + c];
    // Start from the nearest sky block's value (a breadth-first spread over the grid from the
    // sky blocks at the edge of the foreground)
    let mut field = mask.bg.clone();
    let mut seen = mask.sky.clone();
    let mut queue: std::collections::VecDeque<usize> = (0..rows)
        .flat_map(|r| (0..cols).map(move |c| (c, r)))
        .filter(|&(c, r)| {
            sky(c, r)
                && ((c > 0 && !sky(c - 1, r))
                    || (c + 1 < cols && !sky(c + 1, r))
                    || (r > 0 && !sky(c, r - 1))
                    || (r + 1 < rows && !sky(c, r + 1)))
        })
        .map(|(c, r)| r * cols + c)
        .collect();
    if queue.is_empty() {
        // all sky, or no sky to continue from: the blocks keep their own backgrounds
        return (field, 0);
    }
    while let Some(i) = queue.pop_front() {
        let (c, r) = (i % cols, i / cols);
        let near = [
            (c > 0).then(|| i - 1),
            (c + 1 < cols).then(|| i + 1),
            (r > 0).then(|| i - cols),
            (r + 1 < rows).then(|| i + cols),
        ];
        for j in near.into_iter().flatten() {
            if !seen[j] {
                seen[j] = true;
                field[j] = field[i];
                queue.push_back(j);
            }
        }
    }
    let mut grids = vec![Grid::new(cols, rows, mask.sky.clone())];
    while let Some(top) = grids.last().filter(|g| g.cols.max(g.rows) > RELAX_COARSEST) {
        let up = top.coarser();
        if up.cells.is_empty() {
            break;
        }
        grids.push(up);
    }
    let mut work: Vec<(Vec<f32>, Vec<f32>)> = grids[1..]
        .iter()
        .map(|g| {
            (
                vec![0f32; g.cols * g.rows + 1],
                vec![0f32; g.cols * g.rows + 1],
            )
        })
        .collect();
    // One output step (see `fill`) keeps the tolerance above 0 on a noise-free frame
    let tolerance = RELAX_TOLERANCE * mask.noise.max((mask.hi - mask.lo) / 65535.0);
    field.push(0.0);
    let zero = vec![0f32; field.len()];
    let free = &grids[0].cells;
    let mut before: Vec<f32> = free.iter().map(|c| field[c.at as usize]).collect();
    let mut cycles = 0;
    while cycles < RELAX_CYCLES {
        cycles += 1;
        w_cycle(&grids, &mut field, &zero, &mut work);
        let mut change = 0f32;
        for (b, c) in before.iter_mut().zip(free) {
            let v = field[c.at as usize];
            change = change.max((v - *b).abs());
            *b = v;
        }
        if change < tolerance {
            break;
        }
    }
    field.pop();
    (field, cycles)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sky on a linear ramp around a large foreground hole: a ramp is harmonic (each block the
    /// mean of its 4 neighbours), so the relaxed hole must be the ramp itself, within the
    /// relaxation's tolerance, and stay within the range of the sky around it. The hole starts
    /// from the nearest sky block's value, up to 14 blocks away: the cycles get within 0.012 in
    /// 4, while sweeps without the coarse grids' correction are still 0.3 off after 10.
    #[test]
    fn relaxation_converges_to_the_harmonic_fill() {
        let (cols, rows) = (48, 36);
        let ramp = |c: usize, r: usize| 1000.0 + 3.0 * c as f32 + 2.0 * r as f32;
        let hole = |c: usize, r: usize| (4..44).contains(&c) && (4..32).contains(&r);
        let at = |i: usize| (i % cols, i / cols);
        let sky: Vec<bool> = (0..cols * rows).map(|i| !hole(at(i).0, at(i).1)).collect();
        let bg = (0..cols * rows)
            .map(|i| {
                if sky[i] {
                    ramp(at(i).0, at(i).1)
                } else {
                    5000.0
                }
            })
            .collect();
        let m = SkyMask {
            cols,
            rows,
            bg,
            sky,
            noise: 1.0,
            lo: 0.0,
            hi: 6000.0,
        };
        let (field, cycles) = relaxed_field(&m);
        assert!(cycles < RELAX_CYCLES, "{cycles} cycles");
        let tolerance = RELAX_TOLERANCE * m.noise;
        // the sky around the hole bounds it
        let ring = (0..cols * rows).filter(|&i| {
            let (c, r) = at(i);
            m.sky[i] && (3..45).contains(&c) && (3..33).contains(&r)
        });
        let (lo, hi) = ring.fold((f32::MAX, f32::MIN), |(lo, hi), i| {
            (lo.min(m.bg[i]), hi.max(m.bg[i]))
        });
        for (i, &v) in field.iter().enumerate() {
            let (c, r) = at(i);
            if m.sky[i] {
                assert_eq!(v, m.bg[i]);
                continue;
            }
            assert!((lo..=hi).contains(&v), "({c}, {r}): {v} outside {lo}..{hi}");
            let off = (v - ramp(c, r)).abs();
            assert!(off < tolerance, "({c}, {r}): {v} is {off} off the ramp");
        }
    }
}
