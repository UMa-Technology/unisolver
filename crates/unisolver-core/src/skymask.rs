//! Sky map of a wide frame: which 16-px blocks show open sky and which show foreground.
//!
//! A wide night frame often has a lit foreground (a wall, a tree, a rooftop) along one or more
//! of its edges. Its texture outshines the stars of the sky strip, and the solve fails on
//! detections that are not stars. The map here tells the two apart by roughness: the frame is
//! binned 2×2, cut into blocks of 8 binned pixels (16 source pixels), and each block's
//! background (the mean of the middle half of its values) is compared with the median of its
//! 5×5 neighbouring blocks. Open sky is smooth at this scale, whatever its gradient, vignetting
//! or banding; foreground changes from block to block. A block whose background strays from its
//! neighbourhood by more than a fraction of the pixel noise (or of the quantisation step, when
//! the noise is below it) is rough, and a block with a fifth of its 5×5 neighbourhood rough is
//! foreground. A block whose background is not finite (NaN over a float frame's border) is
//! neither sky nor foreground: it is never rough, the neighbourhoods around it count only their
//! finite blocks, and the fill paints it over with the sky.
//!
//! The frame is read in bands of one block row, binned as it is read; no buffer spans the frame.
//!
//! [`fill`] then paints the foreground over: sky pixels keep their values, the rest become the
//! sky background (smoothly continued from the sky blocks) plus noise of the sky's own level,
//! so the star extractor sees open sky everywhere. The result is a 16-bit frame written band
//! by band straight from the source rows.
//!
//! Both run their bands in parallel on the caller's rayon pool (the solvers call them inside
//! their own), and neither result depends on the number of threads.
use crate::frame::{Frame, PixelData};
use crate::{CoreError, Result, SolveOptions};
use rayon::prelude::*;

/// Source pixels merged into one along each axis
pub(crate) const BIN: usize = 2;
/// Block edge in binned pixels (16 source pixels)
pub(crate) const BLOCK: usize = 8;
/// A block is rough when its background strays from its neighbourhood median by more than
/// this many quarters of the noise (a block's background, the mean of the middle half of its 64
/// binned values, carries about 1/5.7 of their noise, so smooth sky stays clear while texture
/// is far above it)
pub(crate) const ROUGH_K: f32 = 3.0;
/// Neighbourhood radius in blocks (a 5×5 window)
pub(crate) const NEIGHBOURHOOD: usize = 2;
/// A block is sky when its neighbourhood has a smaller share of rough blocks than this
pub(crate) const SKY_MAX_ROUGH: f32 = 0.2;
/// The map applies only when at least this share of the blocks is foreground
pub(crate) const MIN_FOREGROUND: f32 = 0.05;
/// ... and at least this share is sky (something is left to solve on)
pub(crate) const MIN_SKY: f32 = 0.15;
/// Values taken from a block's sorted binned pixels: the middle half, ranks 16 to 47 of 64
const IQM_LO: usize = BLOCK * BLOCK / 4;
const IQM_HI: usize = BLOCK * BLOCK * 3 / 4;
/// The noise is measured on every 7th binned pixel along each axis (7 is coprime with the
/// block edge, so the samples do not line up with block edges)
const NOISE_STEP: usize = 7;
/// MAD to standard deviation of a Gaussian
const MAD_TO_SIGMA: f32 = 1.4826;

/// Per-block sky map of a frame
pub(crate) struct SkyMask {
    /// Block grid, columns and rows
    pub cols: usize,
    pub rows: usize,
    /// Block background, in source luma units
    pub bg: Vec<f32>,
    /// Per block, row-major: open sky
    pub sky: Vec<bool>,
    /// 1.4826 × MAD of the binned residuals (source luma units)
    pub noise: f32,
    /// Source luma range (zero for frames too small to map)
    pub lo: f32,
    pub hi: f32,
}

impl SkyMask {
    /// Share of the blocks that are sky
    pub(crate) fn sky_fraction(&self) -> f32 {
        if self.sky.is_empty() {
            return 1.0;
        }
        self.sky.iter().filter(|&&s| s).count() as f32 / self.sky.len() as f32
    }

    /// Whether masking is worth a solve: a foreground to remove and a sky to solve on. The
    /// shares are of the blocks with a finite background: a float frame's empty border (NaN) is
    /// neither, and a frame with nothing finite has nothing to solve on.
    pub(crate) fn applies(&self) -> bool {
        let finite = self.bg.iter().filter(|b| b.is_finite()).count();
        if finite == 0 {
            return false;
        }
        let sky = self.sky.iter().filter(|&&s| s).count() as f32 / finite as f32;
        1.0 - sky >= MIN_FOREGROUND && sky >= MIN_SKY
    }
}

/// Smallest step of the frame's luma in source units, given whether every value of a float
/// frame lies within 0..1 (`unit`): 1 for integer formats; 1/255 for floats that all lie within
/// 0..1, which is how 8-bit images arrive as floats; otherwise 0. Noise below it is quantisation,
/// and the roughness threshold does not follow it any lower. The floats are not required to sit
/// on the k/255 steps: a colour JPEG arrives as RGB-weighted luminance, which falls between them,
/// while its sky still moves in 8-bit steps (a float stack normalised to 0..1 takes the 8-bit
/// step too, which only leaves weak texture on it unmasked).
fn step(pixels: &PixelData, unit: bool) -> f32 {
    match pixels {
        PixelData::LumaF32(_) if unit => 1.0 / 255.0,
        PixelData::LumaF32(_) => 0.0,
        PixelData::Luma8(_) | PixelData::Rgba8(_) | PixelData::Luma16(_) => 1.0,
    }
}

/// The quantisation step of `frame` (see [`step`]) from a pass over its pixels; [`build`] takes
/// it from its own pass instead
#[cfg(test)]
pub(crate) fn quantum(frame: &Frame) -> f32 {
    let PixelData::LumaF32(v) = &frame.pixels else {
        return step(&frame.pixels, false);
    };
    let (w, h) = (frame.width as usize, frame.height as usize);
    let stride = frame.row_stride_bytes.map_or(w, |s| s as usize / 4);
    if w == 0 || h == 0 || stride < w || v.len() < stride * (h - 1) + w {
        return 0.0;
    }
    let unit = (0..h).all(|y| Range::of(&v[y * stride..y * stride + w]).unit);
    step(&frame.pixels, unit)
}

/// `f32::total_cmp` order as an integer: keys compare as their floats do (selecting on keys
/// picks the same values, faster)
fn key(x: f32) -> i32 {
    let b = x.to_bits() as i32;
    b ^ (((b >> 31) as u32) >> 1) as i32
}

/// The float of a [`key`]
fn unkey(k: i32) -> f32 {
    f32::from_bits((k ^ (((k >> 31) as u32) >> 1) as i32) as u32)
}

/// 1.4826 × MAD of `v` (not empty), in `f32::total_cmp` order; `v` is reordered
fn robust_sigma(v: &mut [i32]) -> f32 {
    let mid = v.len() / 2;
    let median = unkey(*v.select_nth_unstable(mid).1);
    for k in v.iter_mut() {
        *k = key((unkey(*k) - median).abs());
    }
    MAD_TO_SIGMA * unkey(*v.select_nth_unstable(mid).1)
}

/// The finite values of some pixels span `lo..=hi`; `unit` says whether every value (non-finite
/// ones included) lies within 0..1
#[derive(Clone, Copy)]
struct Range {
    lo: f32,
    hi: f32,
    unit: bool,
}

impl Range {
    fn of(v: &[f32]) -> Range {
        // On the bits, without branches: the range of the finite values by their keys (the
        // same order, and no NaN to handle), and "within 0..1" as the bits of +0..=1 or -0
        let (mut lo, mut hi, mut outside) = (i32::MAX, i32::MIN, 0u32);
        for &x in v {
            let b = x.to_bits();
            let finite = b & 0x7fff_ffff < 0x7f80_0000;
            lo = lo.min(if finite { key(x) } else { i32::MAX });
            hi = hi.max(if finite { key(x) } else { i32::MIN });
            outside |= u32::from(b > 0x3f80_0000) & u32::from(b != 0x8000_0000);
        }
        // i32::MAX and i32::MIN are keys of NaNs, never of a finite value
        Range {
            lo: if lo == i32::MAX {
                f32::INFINITY
            } else {
                unkey(lo)
            },
            hi: if hi == i32::MIN {
                f32::NEG_INFINITY
            } else {
                unkey(hi)
            },
            unit: outside == 0,
        }
    }

    fn merge(self, other: Range) -> Range {
        Range {
            lo: self.lo.min(other.lo),
            hi: self.hi.max(other.hi),
            unit: self.unit && other.unit,
        }
    }
}

/// One worker's buffers while building: a band of luminance and its binned rows
#[derive(Default)]
struct BandBuffers {
    luma: Vec<f32>,
    binned: Vec<f32>,
}

/// Block row `br` of `frame`: the backgrounds of its blocks into `bg`, its noise samples (the
/// [`key`]s of the residuals at every [`NOISE_STEP`]th binned pixel along each axis, row by row)
/// into `res`, and the range of its pixels
fn block_row(
    frame: &Frame,
    br: usize,
    bg: &mut [f32],
    res: &mut [i32],
    buf: &mut BandBuffers,
) -> Result<Range> {
    let w = frame.width as usize;
    let src_block = BIN * BLOCK;
    let bw = bg.len() * BLOCK;
    frame.to_luma_f32_rows_into(br * src_block, (br + 1) * src_block, &mut buf.luma)?;
    let range = Range::of(&buf.luma);
    // Bin 2×2 the part of the band the block grid covers
    buf.binned.resize(BLOCK * bw, 0.0);
    for (r, out) in buf.binned.chunks_exact_mut(bw).enumerate() {
        let top = &buf.luma[2 * r * w..(2 * r + 1) * w];
        let bottom = &buf.luma[(2 * r + 1) * w..(2 * r + 2) * w];
        for (c, o) in out.iter_mut().enumerate() {
            *o = 0.25 * (top[2 * c] + top[2 * c + 1] + bottom[2 * c] + bottom[2 * c + 1]);
        }
    }
    // Block backgrounds: the mean of the middle half of each block's values (selected on their
    // keys, which reorder them exactly as the floats would be)
    let mut keys = [0i32; BLOCK * BLOCK];
    for (bc, b) in bg.iter_mut().enumerate() {
        for (r, k) in keys.as_chunks_mut::<BLOCK>().0.iter_mut().enumerate() {
            for (k, &v) in k
                .iter_mut()
                .zip(&buf.binned[r * bw + bc * BLOCK..][..BLOCK])
            {
                *k = key(v);
            }
        }
        keys.select_nth_unstable(IQM_HI);
        keys[..IQM_HI].select_nth_unstable(IQM_LO);
        let mid: [f32; IQM_HI - IQM_LO] = std::array::from_fn(|i| unkey(keys[IQM_LO + i]));
        *b = mid.iter().sum::<f32>() / mid.len() as f32;
    }
    // Noise samples: residuals from the block backgrounds
    let first = (br * BLOCK).div_ceil(NOISE_STEP) * NOISE_STEP - br * BLOCK;
    let per_row = bw.div_ceil(NOISE_STEP);
    for (row, y) in res
        .chunks_exact_mut(per_row)
        .zip((first..BLOCK).step_by(NOISE_STEP))
    {
        let line = &buf.binned[y * bw..(y + 1) * bw];
        for (o, x) in row.iter_mut().zip((0..bw).step_by(NOISE_STEP)) {
            *o = key(line[x] - bg[x / BLOCK]);
        }
    }
    Ok(range)
}

/// Side of the block neighbourhood (a 5×5 window)
const SPAN: usize = 2 * NEIGHBOURHOOD + 1;

/// The window rows (or columns) around block `i` of `n`, clamped at the edges of the grid
fn window(i: usize, n: usize) -> [usize; SPAN] {
    std::array::from_fn(|k| (i + k).saturating_sub(NEIGHBOURHOOD).min(n - 1))
}

/// Per block of the `cols` × `rows` grid of backgrounds `bg`, row-major: whether its background
/// strays from the median of its 5×5 neighbourhood by more than `threshold`. The median is that
/// of the finite backgrounds there (a NaN border would otherwise take the middle of the window);
/// a non-finite background is never rough.
fn rough_blocks(bg: &[f32], cols: usize, rows: usize, threshold: f32) -> Vec<bool> {
    let keys: Vec<i32> = bg.iter().map(|&b| key(b)).collect();
    // Sorted keys put the non-finite values at the ends (-NaN and -inf below, inf and NaN above)
    let (lowest, highest) = (key(f32::MIN), key(f32::MAX));
    let mut rough = vec![false; cols * rows];
    rough.par_chunks_mut(cols).enumerate().for_each(|(r, out)| {
        let near_rows = window(r, rows);
        let mut near = [0i32; SPAN * SPAN];
        for (c, o) in out.iter_mut().enumerate() {
            let near_cols = window(c, cols);
            for (n, k) in near.iter_mut().zip(0..SPAN * SPAN) {
                *n = keys[near_rows[k / SPAN] * cols + near_cols[k % SPAN]];
            }
            // the middle of the sorted window (sorting 25 keys beats selecting among them), or
            // of its finite run
            near.sort_unstable();
            let finite = if near[0] >= lowest && near[SPAN * SPAN - 1] <= highest {
                &near[..]
            } else {
                &near
                    [near.partition_point(|&k| k < lowest)..near.partition_point(|&k| k <= highest)]
            };
            let b = bg[r * cols + c];
            *o = b.is_finite()
                && finite
                    .get(finite.len() / 2)
                    .is_some_and(|&med| (b - unkey(med)).abs() > threshold);
        }
    });
    rough
}

/// The sky map of `frame`, read in bands of one block row. Frames under 5×5 blocks come back
/// all sky (nothing to separate). The block rows run in parallel on the current rayon pool;
/// the map does not depend on how many threads it has.
pub(crate) fn build(frame: &Frame) -> Result<SkyMask> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    if w == 0 || h == 0 {
        return Err(CoreError::InvalidInput("frame has zero dimension".into()));
    }
    let src_block = BIN * BLOCK;
    let (cols, rows) = (w / src_block, h / src_block);
    if cols < SPAN || rows < SPAN {
        return Ok(SkyMask {
            cols,
            rows,
            bg: vec![0.0; cols * rows],
            sky: vec![true; cols * rows],
            noise: 0.0,
            lo: 0.0,
            hi: 0.0,
        });
    }

    // Block rows in parallel: block backgrounds, noise samples, range. Each block row owns its
    // slices of the outputs; the samples lie in row-major order, as one pass would take them.
    let per_row = (cols * BLOCK).div_ceil(NOISE_STEP);
    let sampled_rows = |br: usize| (br * BLOCK).div_ceil(NOISE_STEP);
    let mut bg = vec![0f32; cols * rows];
    let mut res = vec![0i32; sampled_rows(rows) * per_row];
    let mut samples = Vec::with_capacity(rows);
    let mut rest = res.as_mut_slice();
    for br in 0..rows {
        let (band, tail) = rest.split_at_mut((sampled_rows(br + 1) - sampled_rows(br)) * per_row);
        samples.push(band);
        rest = tail;
    }
    let ranges = bg
        .par_chunks_mut(cols)
        .zip(samples)
        .enumerate()
        .map_init(BandBuffers::default, |buf, (br, (bg, res))| {
            block_row(frame, br, bg, res, buf)
        })
        .collect::<Result<Vec<Range>>>()?;
    let mut range = ranges.into_iter().fold(
        Range {
            lo: f32::INFINITY,
            hi: f32::NEG_INFINITY,
            unit: true,
        },
        Range::merge,
    );
    // The rows below the block grid count for the range too
    if rows * src_block < h {
        let mut band = Vec::new();
        frame.to_luma_f32_rows_into(rows * src_block, h, &mut band)?;
        range = range.merge(Range::of(&band));
    }
    let (lo, hi) = if range.lo.is_finite() && range.hi.is_finite() {
        (range.lo, range.hi)
    } else {
        (0.0, 0.0)
    };

    // Noise: MAD of the sparse sample of the residuals from the block backgrounds
    let noise = robust_sigma(&mut res);

    // Rough blocks: background far from the neighbourhood median
    let threshold = ROUGH_K * noise.max(step(&frame.pixels, range.unit)) / 4.0;
    let rough = rough_blocks(&bg, cols, rows, threshold);
    // Sky: a rough share of the neighbourhood below the limit (the window is a product of its
    // rows and columns, so the count runs along the rows and then down the columns), and a
    // finite background. A block of NaN (a float frame's empty border) is never rough; as sky it
    // would seed the fill with NaN, so it is not sky and is painted over (and `applies` leaves
    // it out of both shares).
    let across: Vec<u8> = (0..rows * cols)
        .map(|i| {
            let (r, c) = (i / cols, i % cols);
            window(c, cols)
                .iter()
                .filter(|&&cc| rough[r * cols + cc])
                .count() as u8
        })
        .collect();
    let sky = (0..rows * cols)
        .map(|i| {
            let (r, c) = (i / cols, i % cols);
            let n: usize = window(r, rows)
                .iter()
                .map(|&rr| across[rr * cols + c] as usize)
                .sum();
            (n as f32) / ((SPAN * SPAN) as f32) < SKY_MAX_ROUGH && bg[i].is_finite()
        })
        .collect();
    Ok(SkyMask {
        cols,
        rows,
        bg,
        sky,
        noise,
        lo,
        hi,
    })
}

/// Seed of the noise table (fixed, so a filled frame reproduces byte for byte)
pub(crate) const NOISE_SEED: u64 = 0x005e_ed0f_5ca7;
/// Entries of the standard-normal table the fill noise is drawn from
const NOISE_TABLE: usize = 4096;
/// The sky noise at source resolution is measured on every 7th pixel along each axis
const SKY_NOISE_STEP: usize = 7;
/// Source rows converted at a time while writing the filled frame
const FILL_BAND: usize = BIN * BLOCK;

/// SplitMix64 step
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Standard-normal draws (Box–Muller), computed once per fill so the pixel loop has no
/// trigonometry in it
fn noise_table() -> Vec<f32> {
    let mut state = NOISE_SEED;
    let unit = |state: &mut u64| ((splitmix64(state) >> 40) as f32 + 0.5) / (1u64 << 24) as f32;
    (0..NOISE_TABLE)
        .map(|_| {
            let (a, b) = (unit(&mut state), unit(&mut state));
            (-2.0 * a.ln()).sqrt() * (std::f32::consts::TAU * b).cos()
        })
        .collect()
}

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
const RELAX_CYCLES: usize = 10;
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
fn relaxed_field(mask: &SkyMask) -> (Vec<f32>, usize) {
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

/// Bilinear interpolation of the block field at source pixels. Block centres sit at
/// `(c + 0.5) × 16` in source pixels; pixels past the outermost centres, and the rows and
/// columns beyond the block grid, take the nearest block.
struct Surface<'a> {
    field: &'a [f32],
    cols: usize,
    rows: usize,
    /// Per source column: the two block columns, the weight of the second, the block column
    /// the pixel belongs to, and the column's share of the noise hash
    x: Vec<ColumnTap>,
}

#[derive(Clone, Copy)]
struct ColumnTap {
    c0: u32,
    c1: u32,
    frac: f32,
    block: u32,
    hash: u32,
}

/// Source columns `start..end` of one block column whose surface comes from the same two block
/// columns
struct Run {
    start: usize,
    end: usize,
    block: usize,
    c0: u32,
    c1: u32,
}

/// Source luminance to the filled frame's 16 bits: `lo` maps to 0, each unit to `scale` steps
#[derive(Clone, Copy)]
struct Map {
    lo: f32,
    scale: f32,
    /// Only float pixels can be non-finite
    float: bool,
}

impl Map {
    fn new(frame: &Frame, mask: &SkyMask) -> Map {
        Map {
            lo: mask.lo,
            scale: if mask.hi > mask.lo {
                65535.0 / (mask.hi - mask.lo)
            } else {
                0.0
            },
            float: matches!(frame.pixels, PixelData::LumaF32(_)),
        }
    }

    #[inline]
    fn to_u16(self, v: f32) -> u16 {
        ((v - self.lo) * self.scale).round().clamp(0.0, 65535.0) as u16
    }

    /// `src` mapped into `dst`; whether every pixel was finite
    fn pixels(self, src: &[f32], dst: &mut [u16]) -> bool {
        for (o, &v) in dst.iter_mut().zip(src) {
            *o = self.to_u16(v);
        }
        !self.float || src.iter().fold(0u32, |n, v| n | u32::from(!v.is_finite())) == 0
    }
}

/// What [`fill`] paints the foreground with
struct Painter {
    map: Map,
    /// The noise draws at the sky's level
    noise: [f32; NOISE_TABLE],
    /// Along a row, the runs of columns that share a block and the two block columns the
    /// surface comes from; per column, the weight of the second and the column's noise hash
    runs: Vec<Run>,
    frac: Vec<f32>,
    hash: Vec<u16>,
}

impl Painter {
    fn new(map: Map, surface: &Surface, sigma: f32) -> Painter {
        let table = noise_table();
        let mut runs: Vec<Run> = Vec::new();
        for (x, t) in surface.x.iter().enumerate() {
            match runs.last_mut() {
                Some(run) if (run.block, run.c0, run.c1) == (t.block as usize, t.c0, t.c1) => {
                    run.end = x + 1
                }
                _ => runs.push(Run {
                    start: x,
                    end: x + 1,
                    block: t.block as usize,
                    c0: t.c0,
                    c1: t.c1,
                }),
            }
        }
        Painter {
            map,
            noise: std::array::from_fn(|i| sigma * table[i]),
            runs,
            frac: surface.x.iter().map(|t| t.frac).collect(),
            hash: surface.x.iter().map(|t| (t.hash >> 20) as u16).collect(),
        }
    }

    /// Paints row `y` of `dst` (already mapped from the source): its foreground, and given the
    /// source row `src`, its non-finite pixels, become the surface (`surface`, at the block
    /// columns) plus noise
    fn row(&self, y: usize, surface: &[f32], sky: &[bool], src: Option<&[f32]>, dst: &mut [u16]) {
        let map = self.map;
        // The noise index (hash(x) ^ hash(y)) >> 20, its two halves shifted apart
        let ybits = ((y as u32).wrapping_mul(0x85EB_CA6B) >> 20) as u16;
        let ground = |a: f32, d: f32, f: f32, h: u16| {
            map.to_u16(a + d * f + self.noise[usize::from(h ^ ybits) & (NOISE_TABLE - 1)])
        };
        for run in &self.runs {
            let open = sky[run.block];
            if open && src.is_none() {
                continue;
            }
            // the surface along the run: a + (b − a) × weight
            let a = surface[run.c0 as usize];
            let d = surface[run.c1 as usize] - a;
            let span = run.start..run.end;
            let (frac, hash) = (&self.frac[span.clone()], &self.hash[span.clone()]);
            let dst = &mut dst[span.clone()];
            match src {
                Some(src) if open => {
                    for (k, _) in src[span].iter().enumerate().filter(|(_, v)| !v.is_finite()) {
                        dst[k] = ground(a, d, frac[k], hash[k]);
                    }
                }
                _ => {
                    for ((o, &f), &h) in dst.iter_mut().zip(frac).zip(hash) {
                        *o = ground(a, d, f, h);
                    }
                }
            }
        }
    }
}

/// Lower block index and the weight of the upper one at source coordinate `p`
fn tap(p: usize, n: usize) -> (usize, usize, f32) {
    let t = ((p as f32 + 0.5) / (BIN * BLOCK) as f32 - 0.5).clamp(0.0, (n - 1) as f32);
    let i0 = t as usize;
    (i0, (i0 + 1).min(n - 1), t - i0 as f32)
}

impl<'a> Surface<'a> {
    fn new(field: &'a [f32], cols: usize, rows: usize, width: usize) -> Self {
        let x = (0..width)
            .map(|x| {
                let (c0, c1, frac) = tap(x, cols);
                ColumnTap {
                    c0: c0 as u32,
                    c1: c1 as u32,
                    frac,
                    block: (x / (BIN * BLOCK)).min(cols - 1) as u32,
                    hash: (x as u32).wrapping_mul(0x9E37_79B9),
                }
            })
            .collect();
        Surface {
            field,
            cols,
            rows,
            x,
        }
    }

    /// The surface along source row `y`, at the block columns
    fn row(&self, y: usize, out: &mut [f32]) {
        let (r0, r1, fy) = tap(y, self.rows);
        let (a, b) = (
            &self.field[r0 * self.cols..(r0 + 1) * self.cols],
            &self.field[r1 * self.cols..(r1 + 1) * self.cols],
        );
        for ((o, &a), &b) in out.iter_mut().zip(a).zip(b) {
            *o = a + (b - a) * fy;
        }
    }

    /// The surface at column `x` given a row from [`Self::row`]
    #[inline]
    fn at(&self, row: &[f32], x: usize) -> f32 {
        let t = self.x[x];
        let (a, b) = (row[t.c0 as usize], row[t.c1 as usize]);
        a + (b - a) * t.frac
    }
}

/// The sky flags of the block row source row `y` falls in
fn sky_row(mask: &SkyMask, y: usize) -> &[bool] {
    let r = (y / (BIN * BLOCK)).min(mask.rows - 1);
    &mask.sky[r * mask.cols..(r + 1) * mask.cols]
}

/// Robust sigma of the sky at source resolution: the MAD of the sampled differences between
/// sky-block pixels and the surface. (The mask's own noise is that of 2×2-binned pixels.) The
/// sampled rows run in parallel; their samples are taken in row order.
fn source_sky_noise(frame: &Frame, mask: &SkyMask, surface: &Surface) -> Result<f32> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let rows: Vec<usize> = (0..h)
        .step_by(SKY_NOISE_STEP)
        .filter(|&y| sky_row(mask, y).contains(&true))
        .collect();
    let per_row = rows
        .par_iter()
        .map_init(
            || (Vec::new(), vec![0f32; mask.cols]),
            |(line, row), &y| -> Result<Vec<i32>> {
                frame.to_luma_f32_rows_into(y, y + 1, line)?;
                surface.row(y, row);
                let sky = sky_row(mask, y);
                Ok((0..w)
                    .step_by(SKY_NOISE_STEP)
                    .filter(|&x| sky[surface.x[x].block as usize] && line[x].is_finite())
                    .map(|x| key(line[x] - surface.at(row, x)))
                    .collect())
            },
        )
        .collect::<Result<Vec<_>>>()?;
    let mut res = per_row.concat();
    if res.is_empty() {
        // no sky sample: take the binned noise as white and scale it back to source pixels
        return Ok(mask.noise * BIN as f32);
    }
    Ok(robust_sigma(&mut res))
}

/// The frame with its foreground painted over: sky pixels keep their values, every other pixel
/// (and any non-finite one) becomes the sky background surface plus noise of the sky's own
/// level. Luma16, the size of `frame`, with source luminance `[lo, hi]` mapped to 0..65535.
/// The source is read in bands and the output written directly: no full-frame float buffer.
/// The bands run in parallel on the current rayon pool; every pixel depends only on its own
/// position, so the frame is the same byte for byte whatever the number of threads.
pub(crate) fn fill(frame: &Frame, mask: &SkyMask) -> Result<Frame> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    if w == 0 || h == 0 {
        return Err(CoreError::InvalidInput("frame has zero dimension".into()));
    }
    if mask.cols == 0 || mask.rows == 0 {
        return Err(CoreError::InvalidInput("sky map has no blocks".into()));
    }
    // Sky pixels keep their values, so every pixel is mapped to 16 bits while the surface
    // relaxes; the foreground is painted over once the surface and the sky noise are known
    let map = Map::new(frame, mask);
    let mut out = vec![0u16; w * h];
    let (relaxed, finite) = rayon::join(
        || -> Result<(Vec<f32>, f32)> {
            let (field, _) = relaxed_field(mask);
            let sigma =
                source_sky_noise(frame, mask, &Surface::new(&field, mask.cols, mask.rows, w))?;
            Ok((field, sigma))
        },
        || -> Result<Vec<bool>> {
            out.par_chunks_mut(FILL_BAND * w)
                .enumerate()
                .map_init(Vec::new, |band, (i, out)| -> Result<bool> {
                    let y0 = i * FILL_BAND;
                    frame.to_luma_f32_rows_into(y0, y0 + out.len() / w, band)?;
                    Ok(map.pixels(band, out))
                })
                .collect()
        },
    );
    let ((field, sigma), finite) = (relaxed?, finite?);
    let surface = Surface::new(&field, mask.cols, mask.rows, w);
    let painter = Painter::new(map, &surface, sigma);
    out.par_chunks_mut(FILL_BAND * w)
        .enumerate()
        .try_for_each_init(
            || (Vec::new(), vec![0f32; mask.cols]),
            |(band, row), (i, out)| -> Result<()> {
                let y0 = i * FILL_BAND;
                // The source again only where a non-finite pixel is to be painted over
                if !finite[i] {
                    frame.to_luma_f32_rows_into(y0, y0 + out.len() / w, band)?;
                }
                for (k, (y, dst)) in (y0..).zip(out.chunks_exact_mut(w)).enumerate() {
                    surface.row(y, row);
                    let src = (!finite[i]).then(|| &band[k * w..(k + 1) * w]);
                    painter.row(y, row, sky_row(mask, y), src, dst);
                }
                Ok(())
            },
        )?;
    Ok(Frame {
        width: frame.width,
        height: frame.height,
        row_stride_bytes: None,
        pixels: PixelData::Luma16(out),
    })
}

/// Whether a failed solve with `opts` at a horizontal FOV of `fov_deg` takes the fallback:
/// switched on (`SolveOptions::sky_mask`), blind (no tracking hint) and wide (the threshold of the
/// spread centroids, [`crate::spread::MIN_FOV_DEG`])
pub(crate) fn wanted(opts: &SolveOptions, fov_deg: f32) -> bool {
    opts.sky_mask && opts.attitude_hint.is_none() && fov_deg >= crate::spread::MIN_FOV_DEG
}

/// The filled frame, or `None` when the map says masking would not help (see
/// [`SkyMask::applies`])
pub(crate) fn masked_frame(frame: &Frame) -> Result<Option<Frame>> {
    let mask = build(frame)?;
    if !mask.applies() {
        return Ok(None);
    }
    fill(frame, &mask).map(Some)
}

/// What the solvers' sky-mask fallbacks last did on this thread, for the unit tests to check
#[cfg(test)]
pub(crate) mod probe {
    use std::cell::Cell;

    thread_local! {
        /// The pass of the last masked solve with a known FOV
        pub(crate) static PASS: Cell<Option<crate::search::Pass>> = const { Cell::new(None) };
        /// When the last sky map was done, in ms since its solve began
        pub(crate) static MAPPED_MS: Cell<Option<f32>> = const { Cell::new(None) };
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Fixed-seed generator (xorshift64*) with Gaussian draws
    struct Rng(u64);
    impl Rng {
        fn uniform(&mut self) -> f32 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            let v = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D);
            ((v >> 40) as f32 + 0.5) / (1u64 << 24) as f32
        }
        fn gauss(&mut self) -> f32 {
            let (a, b) = (self.uniform(), self.uniform());
            (-2.0 * a.ln()).sqrt() * (std::f32::consts::TAU * b).cos()
        }
    }

    fn f32_frame(w: usize, h: usize, f: impl FnMut(usize, usize) -> f32) -> Frame {
        let mut f = f;
        let mut v = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                v.push(f(x, y));
            }
        }
        Frame {
            width: w as u32,
            height: h as u32,
            row_stride_bytes: None,
            pixels: PixelData::LumaF32(v),
        }
    }

    fn luma8_frame(w: usize, h: usize, mut f: impl FnMut(usize, usize) -> f32) -> Frame {
        let mut v = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                v.push(f(x, y).round().clamp(0.0, 255.0) as u8);
            }
        }
        Frame {
            width: w as u32,
            height: h as u32,
            row_stride_bytes: None,
            pixels: PixelData::Luma8(v),
        }
    }

    fn luma8(w: usize, h: usize) -> Frame {
        luma8_frame(w, h, |_, _| 10.0)
    }

    fn luma16(w: usize, h: usize) -> Frame {
        Frame {
            width: w as u32,
            height: h as u32,
            row_stride_bytes: None,
            pixels: PixelData::Luma16(vec![1000; w * h]),
        }
    }

    /// Values k/255: an 8-bit grey image read as floats
    fn f32_from_u8(w: usize, h: usize) -> Frame {
        f32_frame(w, h, |x, y| ((x * 7 + y * 3) % 256) as f32 / 255.0)
    }

    /// RGB-weighted luminance of 8-bit colour pixels scaled to 0..1, as a colour JPEG arrives:
    /// within 0..1 but between the k/255 steps
    fn f32_from_rgb8(w: usize, h: usize) -> Frame {
        f32_frame(w, h, |x, y| {
            let (r, g, b) = (
                (x * 7 + y * 3) % 256,
                (x * 5 + y * 11) % 256,
                (x * 13 + y) % 256,
            );
            (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32) / 255.0
        })
    }

    /// Floats in physical units with no grid: uniform noise in 0..1000
    fn f32_noise(w: usize, h: usize) -> Frame {
        let mut rng = Rng(7);
        f32_frame(w, h, |_, _| 1000.0 * rng.uniform())
    }

    fn flat_frame(w: usize, h: usize) -> Frame {
        f32_frame(w, h, |_, _| 500.0)
    }

    /// Smooth sky of the synthetic frames: 1000 plus 0.5 per pixel along x
    fn sky_level(x: usize) -> f32 {
        1000.0 + 0.5 * x as f32
    }

    /// 1024×768 LumaF32: the smooth sky with noise σ = 4 and nothing else
    pub(crate) fn clean_sky_frame() -> Frame {
        let mut rng = Rng(5);
        f32_frame(1024, 768, |x, _| sky_level(x) + 4.0 * rng.gauss())
    }

    /// 1024×768 LumaF32: smooth sky with noise σ = 4; columns >= 512 get +600 plus a texture of
    /// 40-px-period sinusoids (amplitude 150 along each axis) and blobs of 3–8 px every 12 px
    pub(crate) fn textured_frame() -> Frame {
        let mut rng = Rng(1);
        f32_frame(1024, 768, |x, y| {
            let v = sky_level(x) + 4.0 * rng.gauss();
            if x >= 512 {
                textured(v, x, y)
            } else {
                v
            }
        })
    }

    /// `v` with the foreground texture of the textured frames at (x, y): +600, the two
    /// sinusoids and the blobs
    fn textured(mut v: f32, x: usize, y: usize) -> f32 {
        let tau = std::f32::consts::TAU;
        v += 600.0 + 150.0 * (tau * x as f32 / 40.0).sin() + 150.0 * (tau * y as f32 / 40.0).sin();
        let (i, j) = (x / 12, y / 12);
        let radius = 1.5 + ((i + j) % 6) as f32 / 2.0 + 1.0;
        let (dx, dy) = (
            x as f32 - (i * 12 + 6) as f32,
            y as f32 - (j * 12 + 6) as f32,
        );
        if dx * dx + dy * dy <= radius * radius {
            v += 400.0;
        }
        v
    }

    /// 1024×768 LumaF32 without any noise: a flat sky of 1000 left of x = 640 and the textured
    /// foreground right of it. Most noise samples fall on the flat sky, so the noise estimate is 0.
    fn noise_free_frame() -> Frame {
        f32_frame(1024, 768, |x, y| {
            if x >= 640 {
                textured(1000.0, x, y)
            } else {
                1000.0
            }
        })
    }

    /// Luma8 1024×768, no noise: rows ramp 20 -> 60 DN, so 1-DN steps every ~19 rows
    fn banded_luma8() -> Frame {
        luma8_frame(1024, 768, |_, y| 20.0 + 40.0 * y as f32 / 767.0)
    }

    /// Luma8 1536×1024: 40 DN at the centre falling as cos^4 of the field angle to 60% at the
    /// corners, noise σ = 1.5 DN
    fn vignetted_luma8() -> Frame {
        let (w, h) = (1536usize, 1024usize);
        let rmax2 = ((w * w + h * h) as f32) / 4.0;
        // cos^4 = 0.6 at the corners: tan^2 = 1/sqrt(0.6) - 1
        let focal2 = rmax2 / (1.0 / 0.6f32.sqrt() - 1.0);
        let mut rng = Rng(2);
        luma8_frame(w, h, |x, y| {
            let (dx, dy) = (x as f32 - w as f32 / 2.0, y as f32 - h as f32 / 2.0);
            let cos2 = 1.0 / (1.0 + (dx * dx + dy * dy) / focal2);
            40.0 * cos2 * cos2 + 1.5 * rng.gauss()
        })
    }

    /// 1024×768 LumaF32: smooth sky (noise σ = 4) with 60 stars, Gaussian σ = 2.5 px, peak 200
    /// times the noise
    fn starry_frame() -> Frame {
        let (w, h) = (1024usize, 768usize);
        let mut rng = Rng(3);
        let stars: Vec<(f32, f32)> = (0..60)
            .map(|_| {
                (
                    rng.uniform() * (w - 20) as f32 + 10.0,
                    rng.uniform() * (h - 20) as f32 + 10.0,
                )
            })
            .collect();
        let mut img = f32_frame(w, h, |x, _| sky_level(x) + 4.0 * rng.gauss());
        if let PixelData::LumaF32(v) = &mut img.pixels {
            for (sx, sy) in stars {
                for y in (sy as usize).saturating_sub(12)..(sy as usize + 13).min(h) {
                    for x in (sx as usize).saturating_sub(12)..(sx as usize + 13).min(w) {
                        let d2 = (x as f32 - sx).powi(2) + (y as f32 - sy).powi(2);
                        v[y * w + x] += 800.0 * (-d2 / (2.0 * 2.5 * 2.5)).exp();
                    }
                }
            }
        }
        img
    }

    /// Luma16 1936×1096 RGGB mosaic of a smooth sky: channel gains 1.0/0.6/0.6/0.4, noise 30 DN
    fn bayer_frame() -> Frame {
        let (w, h) = (1936usize, 1096usize);
        let mut rng = Rng(4);
        let mut v = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let gain = [1.0, 0.6, 0.6, 0.4][(y % 2) * 2 + x % 2];
                v.push((20000.0 * gain + 0.5 * x as f32 + 30.0 * rng.gauss()).max(0.0) as u16);
            }
        }
        Frame {
            width: w as u32,
            height: h as u32,
            row_stride_bytes: None,
            pixels: PixelData::Luma16(v),
        }
    }

    /// The sky flags of the blocks (col, row) where `pick` holds, row-major
    fn blocks_where<'a>(
        m: &'a SkyMask,
        pick: impl Fn(usize, usize) -> bool + 'a,
    ) -> impl Iterator<Item = bool> + 'a {
        (0..m.rows)
            .flat_map(move |r| (0..m.cols).map(move |c| (c, r)))
            .filter(move |&(c, r)| pick(c, r))
            .map(move |(c, r)| m.sky[r * m.cols + c])
    }

    #[test]
    fn textured_band_is_foreground_and_sky_is_not() {
        let m = build(&textured_frame()).unwrap();
        assert!(m.applies());
        let f = m.sky_fraction();
        assert!((0.40..=0.60).contains(&f), "{f}");
        assert!(blocks_where(&m, |c, _| c < m.cols / 3).all(|s| s)); // left third: sky
        assert!(blocks_where(&m, |c, _| c > 2 * m.cols / 3).all(|s| !s)); // right third: not
    }

    #[test]
    fn eight_bit_banding_is_sky() {
        let m = build(&banded_luma8()).unwrap();
        assert!(m.sky_fraction() >= 0.95 && !m.applies());
    }

    #[test]
    fn vignetting_is_sky() {
        assert!(!build(&vignetted_luma8()).unwrap().applies());
    }

    #[test]
    fn bright_stars_leave_sky_alone() {
        assert!(!build(&starry_frame()).unwrap().applies());
    }

    #[test]
    fn bayer_mosaic_is_sky() {
        assert!(!build(&bayer_frame()).unwrap().applies());
    }

    #[test]
    fn tiny_frames_never_apply() {
        assert!(!build(&flat_frame(64, 48)).unwrap().applies());
    }

    #[test]
    fn quantum_follows_the_pixel_format() {
        assert_eq!(quantum(&luma8(8, 8)), 1.0);
        assert_eq!(quantum(&luma16(8, 8)), 1.0);
        assert!((quantum(&f32_from_u8(8, 8)) - 1.0 / 255.0).abs() < 1e-9);
        // A colour JPEG's luminance falls between the k/255 steps and is still 8-bit
        assert!((quantum(&f32_from_rgb8(8, 8)) - 1.0 / 255.0).abs() < 1e-9);
        assert_eq!(quantum(&f32_noise(8, 8)), 0.0);
    }

    /// Source luma of a LumaF32 frame
    fn src(f: &Frame, x: usize, y: usize) -> f32 {
        let PixelData::LumaF32(v) = &f.pixels else {
            panic!("LumaF32 expected")
        };
        v[y * f.width as usize + x]
    }

    fn u16_pixels(f: &Frame) -> &[u16] {
        let PixelData::Luma16(v) = &f.pixels else {
            panic!("Luma16 expected")
        };
        v
    }

    /// Robust sigma (1.4826 × MAD) of `v`
    fn robust_sigma(mut v: Vec<f32>) -> f32 {
        let mid = v.len() / 2;
        let median = *v.select_nth_unstable_by(mid, f32::total_cmp).1;
        for x in v.iter_mut() {
            *x = (*x - median).abs();
        }
        MAD_TO_SIGMA * *v.select_nth_unstable_by(mid, f32::total_cmp).1
    }

    /// Of the filled textured frame, in Luma16 units: mean and robust sigma of the right third,
    /// the sky background next to the foreground edge, and the sky's own robust sigma
    fn right_third_stats() -> (f32, f32, f32, f32) {
        let f = textured_frame();
        let m = build(&f).unwrap();
        let g = fill(&f, &m).unwrap();
        let px = u16_pixels(&g);
        let scale = 65535.0 / (m.hi - m.lo);
        let right: Vec<f32> = (0..768)
            .flat_map(|y| (683..1024).map(move |x| (x, y)))
            .map(|(x, y)| px[y * 1024 + x] as f32)
            .collect();
        let mean = right.iter().sum::<f32>() / right.len() as f32;
        let sigma = robust_sigma(right);
        // the sky meets the foreground at the rightmost sky block (the map keeps a margin of
        // blocks around the texture), so that is the edge the fill continues from
        let edge = (0..m.rows)
            .flat_map(|r| (0..m.cols).map(move |c| (c, r)))
            .filter(|&(c, r)| m.sky[r * m.cols + c])
            .map(|(c, _)| c)
            .max()
            .unwrap();
        let sky_bg = (sky_level(edge * 16 + 8) - m.lo) * scale;
        let sky_sigma = scale
            * robust_sigma(
                (0..768)
                    .flat_map(|y| (0..300).map(move |x| (x, y)))
                    .map(|(x, y)| src(&f, x, y) - sky_level(x))
                    .collect(),
            );
        (mean, sigma, sky_bg, sky_sigma)
    }

    /// 5000×3400 Rgba8: faint sky noise on the left half, strong texture on the right
    fn large_rgba8() -> Frame {
        let (w, h) = (5000usize, 3400usize);
        let mut v = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let hash =
                    (x as u32).wrapping_mul(0x9E37_79B9) ^ (y as u32).wrapping_mul(0x85EB_CA6B);
                let hash = (hash ^ (hash >> 15)).wrapping_mul(0x2C1B_3C6D);
                let g = if x >= w / 2 {
                    20 + (hash >> 8) % 200
                } else {
                    20 + (hash >> 8) % 3
                } as u8;
                v.extend_from_slice(&[g, g, g, 255]);
            }
        }
        Frame {
            width: w as u32,
            height: h as u32,
            row_stride_bytes: None,
            pixels: PixelData::Rgba8(v),
        }
    }

    #[test]
    fn fill_keeps_sky_pixels_and_size() {
        let f = textured_frame();
        let m = build(&f).unwrap();
        let g = fill(&f, &m).unwrap();
        assert_eq!((g.width, g.height), (f.width, f.height));
        let px = u16_pixels(&g);
        // a sky pixel maps linearly from [lo, hi] to 0..65535, within 1 DN
        for (x, y) in [(10, 10), (200, 400), (300, 700)] {
            let want = ((src(&f, x, y) - m.lo) / (m.hi - m.lo) * 65535.0).round();
            assert!((px[y * 1024 + x] as f32 - want).abs() <= 1.0);
        }
    }

    #[test]
    fn fill_noise_matches_the_sky() {
        // right-third pixels of the filled frame: mean within 3 noise of the sky background next
        // to the edge, robust sigma within 30% of the sky's, mapped to Luma16 units
        let (mean, sigma, sky_bg, sky_sigma) = right_third_stats();
        assert!((mean - sky_bg).abs() < 3.0 * sky_sigma);
        assert!((sigma / sky_sigma - 1.0).abs() < 0.3);
    }

    #[test]
    fn fill_is_deterministic() {
        let f = textured_frame();
        let m = build(&f).unwrap();
        assert_eq!(
            u16_pixels(&fill(&f, &m).unwrap()),
            u16_pixels(&fill(&f, &m).unwrap())
        );
    }

    #[test]
    fn fill_streams_large_frames() {
        // 5000x3400 (17 Mpx, above BANDED_ABOVE_PX) Rgba8 with a textured right half
        let g = masked_frame(&large_rgba8()).unwrap().expect("applies");
        assert!(matches!(g.pixels, PixelData::Luma16(_)));
        assert_eq!((g.width, g.height), (5000, 3400));
    }

    #[test]
    fn nothing_to_mask_gives_none() {
        assert!(masked_frame(&starry_frame()).unwrap().is_none());
    }

    #[test]
    fn only_blind_wide_solves_take_the_mask() {
        let mut o = SolveOptions::new(30.0);
        assert!(o.sky_mask, "on by default");
        assert!(wanted(&o, crate::spread::MIN_FOV_DEG));
        assert!(!wanted(&o, 9.9));
        // Tracking never takes it
        o.attitude_hint = Some([1.0, 0.0, 0.0, 0.0]);
        assert!(!wanted(&o, 30.0));
        // The switch turns it off
        let mut o = SolveOptions::new(30.0);
        o.sky_mask = false;
        assert!(!wanted(&o, 30.0));
    }

    #[test]
    fn extremes_cover_every_finite_pixel() {
        // the last rows (below the block grid) hold the extremes; a NaN is ignored
        let mut f = flat_frame(1024, 770);
        if let PixelData::LumaF32(v) = &mut f.pixels {
            v[769 * 1024 + 3] = 900.0;
            v[768 * 1024 + 5] = 100.0;
            v[10] = f32::NAN;
            v[11] = f32::INFINITY;
        }
        let m = build(&f).unwrap();
        assert_eq!((m.lo, m.hi), (100.0, 900.0));
    }

    /// Whole blocks of NaN (a float frame's empty border) are never sky: the relaxation would
    /// carry their NaN across the foreground, and the filled frame would be 0 there
    #[test]
    fn non_finite_blocks_are_not_sky() {
        let mut f = textured_frame();
        if let PixelData::LumaF32(v) = &mut f.pixels {
            for row in v.as_chunks_mut::<1024>().0 {
                row[960..].fill(f32::NAN);
            }
        }
        let m = build(&f).unwrap();
        assert!(m.applies());
        assert!(
            m.bg.iter().zip(&m.sky).all(|(b, &s)| b.is_finite() || !s),
            "a sky block with a non-finite background"
        );
        let (field, _) = relaxed_field(&m);
        assert!(field.iter().all(|v| v.is_finite()));
        // The foreground and the NaN columns fill with the sky continued from the edge, as on
        // the frame without NaN (`fill_noise_matches_the_sky`)
        let g = fill(&f, &m).unwrap();
        let px = u16_pixels(&g);
        let scale = 65535.0 / (m.hi - m.lo);
        let edge = (0..m.rows * m.cols)
            .filter(|&i| m.sky[i])
            .map(|i| i % m.cols)
            .max()
            .unwrap();
        let sky_bg = (sky_level(edge * 16 + 8) - m.lo) * scale;
        for xs in [700..940, 960..1024] {
            let painted: Vec<f32> = (0..768)
                .flat_map(|y| xs.clone().map(move |x| px[y * 1024 + x] as f32))
                .collect();
            assert!(painted.iter().all(|&p| p > 0.0), "{xs:?}: painted 0");
            let mean = painted.iter().sum::<f32>() / painted.len() as f32;
            assert!(
                (mean - sky_bg).abs() < 3.0 * 4.0 * scale,
                "{xs:?}: {mean} vs {sky_bg}"
            );
        }
    }

    /// `f` with NaN over a border 64 px deep along one edge (0 top, 1 bottom, 2 left, 3 right)
    fn with_nan_border(mut f: Frame, edge: usize) -> Frame {
        let w = f.width as usize;
        let h = f.height as usize;
        if let PixelData::LumaF32(v) = &mut f.pixels {
            for (y, row) in v.chunks_exact_mut(w).enumerate() {
                for (x, p) in row.iter_mut().enumerate() {
                    if [y < 64, y >= h - 64, x < 64, x >= w - 64][edge] {
                        *p = f32::NAN;
                    }
                }
            }
        }
        f
    }

    /// A float frame's empty border is neither sky nor foreground: clean sky with NaN along an
    /// edge (64 px, 8% of the blocks or more) has nothing to mask, and a real foreground beside
    /// the border still has. The sky's gradient runs along the border: across it, the blocks
    /// next to the border are compared with neighbours on one side only, whose median lies a
    /// block's gradient away: on this sky (8 units a block, 3 times the threshold) a strip of 3
    /// or 4 block columns (5–7% of the finite blocks) reads as foreground.
    #[test]
    fn non_finite_blocks_are_not_foreground() {
        for edge in 0..4 {
            let mut rng = Rng(5);
            let along = f32_frame(1024, 768, |x, y| {
                sky_level(if edge < 2 { x } else { y }) + 4.0 * rng.gauss()
            });
            let m = build(&with_nan_border(along, edge)).unwrap();
            let blank = m.bg.iter().filter(|b| !b.is_finite()).count();
            assert!(blank * 20 > m.bg.len(), "edge {edge}: {blank} blank blocks");
            assert!(!m.applies(), "edge {edge}: sky {}", m.sky_fraction());
            assert!(build(&with_nan_border(textured_frame(), edge))
                .unwrap()
                .applies());
        }
        // Nothing finite: nothing to solve on
        assert!(!build(&f32_frame(1024, 768, |_, _| f32::NAN))
            .unwrap()
            .applies());
    }

    /// A block's neighbourhood median is taken over its finite neighbours: a block in the
    /// corner of an L of NaN blocks, 16 of its 25, is still compared with the rest
    #[test]
    fn a_block_in_a_nan_corner_is_compared_with_its_finite_neighbours() {
        let (cols, rows) = (8, 8);
        let mut bg: Vec<f32> = (0..cols * rows)
            .map(|i| {
                if i / cols < 2 || i % cols < 2 {
                    f32::NAN
                } else {
                    100.0
                }
            })
            .collect();
        // texture: a bright block in the corner
        bg[2 * cols + 2] = 200.0;
        let rough = rough_blocks(&bg, cols, rows, 1.0);
        assert!(rough[2 * cols + 2]);
        assert_eq!(rough.iter().filter(|&&r| r).count(), 1);
    }

    #[test]
    fn non_finite_pixels_are_filled_and_values_clamped() {
        let mut f = textured_frame();
        if let PixelData::LumaF32(v) = &mut f.pixels {
            v[10 * 1024 + 10] = f32::NAN;
        }
        let m = build(&f).unwrap();
        let g = fill(&f, &m).unwrap();
        let px = u16_pixels(&g);
        // filled with background plus noise: near the neighbours, not 0 or 65535
        let near = px[10 * 1024 + 20] as f32;
        assert!((px[10 * 1024 + 10] as f32 - near).abs() < 2000.0);
    }

    /// `f`, run inside a rayon pool of `threads` threads
    fn with_threads<T: Send>(threads: usize, f: impl FnOnce() -> T + Send) -> T {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
            .install(f)
    }

    #[test]
    fn build_does_not_depend_on_the_thread_count() {
        let f = textured_frame();
        let (a, b) = (
            with_threads(1, || build(&f).unwrap()),
            with_threads(4, || build(&f).unwrap()),
        );
        assert_eq!(a.sky, b.sky);
        let bits = |m: &SkyMask| -> Vec<u32> { m.bg.iter().map(|v| v.to_bits()).collect() };
        assert_eq!(bits(&a), bits(&b));
        let scalars = |m: &SkyMask| [m.noise, m.lo, m.hi].map(f32::to_bits);
        assert_eq!(scalars(&a), scalars(&b));
    }

    #[test]
    fn fill_does_not_depend_on_the_thread_count() {
        let f = textured_frame();
        let m = build(&f).unwrap();
        let (a, b) = (
            with_threads(1, || fill(&f, &m).unwrap()),
            with_threads(4, || fill(&f, &m).unwrap()),
        );
        assert_eq!(u16_pixels(&a), u16_pixels(&b));
    }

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

    #[test]
    fn relaxation_stops_when_noise_is_zero() {
        let f = noise_free_frame();
        let m = build(&f).unwrap();
        assert_eq!(m.noise, 0.0);
        assert!(m.applies());
        let (field, cycles) = relaxed_field(&m);
        // stopped by its tolerance, not by the cycle limit
        assert!(cycles < RELAX_CYCLES, "{cycles} cycles");
        // the foreground continues the flat sky, and the frame fills
        let worst = field.iter().map(|v| (v - 1000.0).abs()).fold(0.0, f32::max);
        assert!(worst < 0.01, "{worst}");
        assert!(fill(&f, &m).is_ok());
    }
}
