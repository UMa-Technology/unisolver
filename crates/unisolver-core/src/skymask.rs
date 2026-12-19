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
//! foreground.
//!
//! The frame is read in bands of one block row, and the only large buffer is the binned
//! image, a quarter of the pixels as `f32`: one byte per source pixel.
//!
//! [`fill`] then paints the foreground over: sky pixels keep their values, the rest become the
//! sky background (smoothly continued from the sky blocks) plus noise of the sky's own level,
//! so the star extractor sees open sky everywhere. The result is a 16-bit frame written band
//! by band straight from the source rows.
use crate::frame::{Frame, PixelData};
use crate::{CoreError, Result, SolveOptions};

/// Source pixels merged into one along each axis
pub(crate) const BIN: usize = 2;
/// Block edge in binned pixels (16 source pixels)
pub(crate) const BLOCK: usize = 8;
/// A block is rough when its background strays from its neighbourhood median by more than
/// this many quarters of the noise (a block mean carries about an eighth of the pixel noise,
/// so smooth sky stays clear while texture is far above it)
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

    /// Whether masking is worth a solve: a foreground to remove and a sky to solve on
    pub(crate) fn applies(&self) -> bool {
        let sky = self.sky_fraction();
        1.0 - sky >= MIN_FOREGROUND && sky >= MIN_SKY
    }
}

/// Smallest step of the frame's luma in source units: 1 for integer formats; 1/255 for floats
/// that all lie within 0..1, which is how 8-bit images arrive as floats; otherwise 0. Noise below
/// it is quantisation, and the roughness threshold does not follow it any lower. The floats are
/// not required to sit on the k/255 steps: a colour JPEG arrives as RGB-weighted luminance, which
/// falls between them, while its sky still moves in 8-bit steps (a float stack normalised to 0..1
/// takes the 8-bit step too, which only leaves weak texture on it unmasked).
pub(crate) fn quantum(frame: &Frame) -> f32 {
    let v = match &frame.pixels {
        PixelData::Luma8(_) | PixelData::Rgba8(_) | PixelData::Luma16(_) => return 1.0,
        PixelData::LumaF32(v) => v,
    };
    let (w, h) = (frame.width as usize, frame.height as usize);
    let stride = frame.row_stride_bytes.map_or(w, |s| s as usize / 4);
    if w == 0 || h == 0 || stride < w || v.len() < stride * (h - 1) + w {
        return 0.0;
    }
    let unit = (0..h).all(|y| {
        v[y * stride..y * stride + w]
            .iter()
            .all(|x| (0.0..=1.0).contains(x))
    });
    if unit {
        1.0 / 255.0
    } else {
        0.0
    }
}

/// Widen `[lo, hi]` over the finite values of `v`
fn extend_range(v: &[f32], lo: &mut f32, hi: &mut f32) {
    for &x in v.iter().filter(|x| x.is_finite()) {
        *lo = lo.min(x);
        *hi = hi.max(x);
    }
}

/// The sky map of `frame`, read in bands of one block row. Frames under 5×5 blocks come back
/// all sky (nothing to separate).
pub(crate) fn build(frame: &Frame) -> Result<SkyMask> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    if w == 0 || h == 0 {
        return Err(CoreError::InvalidInput("frame has zero dimension".into()));
    }
    let src_block = BIN * BLOCK;
    let (cols, rows) = (w / src_block, h / src_block);
    let min_blocks = 2 * NEIGHBOURHOOD + 1;
    if cols < min_blocks || rows < min_blocks {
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

    // Bin 2×2 band by band, over the part of the frame the block grid covers
    let (bw, bh) = (cols * BLOCK, rows * BLOCK);
    let mut binned = vec![0f32; bw * bh];
    let mut band = Vec::new();
    let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for br in 0..rows {
        frame.to_luma_f32_rows_into(br * src_block, (br + 1) * src_block, &mut band)?;
        extend_range(&band, &mut lo, &mut hi);
        for r in 0..BLOCK {
            let top = &band[2 * r * w..(2 * r + 1) * w];
            let bottom = &band[(2 * r + 1) * w..(2 * r + 2) * w];
            let out = &mut binned[(br * BLOCK + r) * bw..(br * BLOCK + r + 1) * bw];
            for (c, o) in out.iter_mut().enumerate() {
                *o = 0.25 * (top[2 * c] + top[2 * c + 1] + bottom[2 * c] + bottom[2 * c + 1]);
            }
        }
    }
    // The rows below the block grid count for the range too
    if rows * src_block < h {
        frame.to_luma_f32_rows_into(rows * src_block, h, &mut band)?;
        extend_range(&band, &mut lo, &mut hi);
    }
    drop(band);
    if !(lo.is_finite() && hi.is_finite()) {
        (lo, hi) = (0.0, 0.0);
    }

    // Block backgrounds: the mean of the middle half of each block's values
    let mut bg = vec![0f32; cols * rows];
    let mut vals = [0f32; BLOCK * BLOCK];
    for br in 0..rows {
        for bc in 0..cols {
            for r in 0..BLOCK {
                let start = (br * BLOCK + r) * bw + bc * BLOCK;
                vals[r * BLOCK..(r + 1) * BLOCK].copy_from_slice(&binned[start..start + BLOCK]);
            }
            vals.select_nth_unstable_by(IQM_HI, f32::total_cmp);
            vals[..IQM_HI].select_nth_unstable_by(IQM_LO, f32::total_cmp);
            let mid = &vals[IQM_LO..IQM_HI];
            bg[br * cols + bc] = mid.iter().sum::<f32>() / mid.len() as f32;
        }
    }

    // Noise: MAD of a sparse sample of the residuals from the block backgrounds
    let mut res = Vec::with_capacity((bw / NOISE_STEP + 1) * (bh / NOISE_STEP + 1));
    for y in (0..bh).step_by(NOISE_STEP) {
        for x in (0..bw).step_by(NOISE_STEP) {
            res.push(binned[y * bw + x] - bg[(y / BLOCK) * cols + x / BLOCK]);
        }
    }
    drop(binned);
    let mid = res.len() / 2;
    let median = *res.select_nth_unstable_by(mid, f32::total_cmp).1;
    for r in res.iter_mut() {
        *r = (*r - median).abs();
    }
    let noise = MAD_TO_SIGMA * *res.select_nth_unstable_by(mid, f32::total_cmp).1;

    // Rough blocks: background far from the neighbourhood median
    let threshold = ROUGH_K * noise.max(quantum(frame)) / 4.0;
    let span = 2 * NEIGHBOURHOOD + 1;
    let window = |c: usize, r: usize| {
        (0..span * span).map(move |i| {
            let cc = (c + i % span).saturating_sub(NEIGHBOURHOOD).min(cols - 1);
            let rr = (r + i / span).saturating_sub(NEIGHBOURHOOD).min(rows - 1);
            rr * cols + cc
        })
    };
    let mut rough = vec![false; cols * rows];
    let mut near = [0f32; 25];
    for r in 0..rows {
        for c in 0..cols {
            for (n, i) in near.iter_mut().zip(window(c, r)) {
                *n = bg[i];
            }
            let med = *near
                .select_nth_unstable_by(span * span / 2, f32::total_cmp)
                .1;
            rough[r * cols + c] = (bg[r * cols + c] - med).abs() > threshold;
        }
    }
    // Sky: a rough share of the neighbourhood below the limit
    let mut sky = vec![false; cols * rows];
    for r in 0..rows {
        for c in 0..cols {
            let n = window(c, r).filter(|&i| rough[i]).count();
            sky[r * cols + c] = (n as f32) / ((span * span) as f32) < SKY_MAX_ROUGH;
        }
    }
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
/// Foreground block backgrounds are relaxed until the largest change is under this share of
/// the noise, or for at most this many sweeps
const RELAX_TOLERANCE: f32 = 0.01;
const RELAX_MAX_SWEEPS: usize = 300;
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

/// Block backgrounds with the foreground blocks continued from the sky: sky blocks keep their
/// own value, every other block relaxes to the mean of its 4 neighbours, so the foreground gets
/// a smooth surface that meets the sky at its edge.
fn relaxed_field(mask: &SkyMask) -> Vec<f32> {
    let (cols, rows) = (mask.cols, mask.rows);
    // Start from the nearest sky block's value (a breadth-first spread over the grid), so the
    // sweeps below only smooth what is left and converge well inside the sweep limit
    let mut field = mask.bg.clone();
    let mut seen = mask.sky.clone();
    let mut queue: std::collections::VecDeque<usize> =
        (0..cols * rows).filter(|&i| mask.sky[i]).collect();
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
    let tolerance = RELAX_TOLERANCE * mask.noise;
    for _ in 0..RELAX_MAX_SWEEPS {
        let mut change = 0.0f32;
        for r in 0..rows {
            for c in 0..cols {
                let i = r * cols + c;
                if mask.sky[i] {
                    continue;
                }
                let (mut acc, mut k) = (0.0f32, 0.0f32);
                if c > 0 {
                    acc += field[i - 1];
                    k += 1.0;
                }
                if c + 1 < cols {
                    acc += field[i + 1];
                    k += 1.0;
                }
                if r > 0 {
                    acc += field[i - cols];
                    k += 1.0;
                }
                if r + 1 < rows {
                    acc += field[i + cols];
                    k += 1.0;
                }
                let new = acc / k;
                change = change.max((new - field[i]).abs());
                field[i] = new;
            }
        }
        if change < tolerance {
            break;
        }
    }
    field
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

/// Robust sigma of the sky at source resolution: the MAD of the sampled differences between
/// sky-block pixels and the surface. (The mask's own noise is that of 2×2-binned pixels.)
fn source_sky_noise(frame: &Frame, mask: &SkyMask, surface: &Surface) -> Result<f32> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let mut res = Vec::new();
    let mut line = Vec::new();
    let mut row = vec![0f32; mask.cols];
    for y in (0..h).step_by(SKY_NOISE_STEP) {
        let sky_row = &mask.sky[(y / (BIN * BLOCK)).min(mask.rows - 1) * mask.cols..];
        if !sky_row[..mask.cols].iter().any(|&s| s) {
            continue;
        }
        frame.to_luma_f32_rows_into(y, y + 1, &mut line)?;
        surface.row(y, &mut row);
        for x in (0..w).step_by(SKY_NOISE_STEP) {
            let v = line[x];
            if sky_row[surface.x[x].block as usize] && v.is_finite() {
                res.push(v - surface.at(&row, x));
            }
        }
    }
    if res.is_empty() {
        // no sky sample: take the binned noise as white and scale it back to source pixels
        return Ok(mask.noise * BIN as f32);
    }
    let mid = res.len() / 2;
    let median = *res.select_nth_unstable_by(mid, f32::total_cmp).1;
    for r in res.iter_mut() {
        *r = (*r - median).abs();
    }
    Ok(MAD_TO_SIGMA * *res.select_nth_unstable_by(mid, f32::total_cmp).1)
}

/// The frame with its foreground painted over: sky pixels keep their values, every other pixel
/// (and any non-finite one) becomes the sky background surface plus noise of the sky's own
/// level. Luma16, the size of `frame`, with source luminance `[lo, hi]` mapped to 0..65535.
/// The source is read in bands and the output written directly: no full-frame float buffer.
pub(crate) fn fill(frame: &Frame, mask: &SkyMask) -> Result<Frame> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    if w == 0 || h == 0 {
        return Err(CoreError::InvalidInput("frame has zero dimension".into()));
    }
    if mask.cols == 0 || mask.rows == 0 {
        return Err(CoreError::InvalidInput("sky map has no blocks".into()));
    }
    let field = relaxed_field(mask);
    let surface = Surface::new(&field, mask.cols, mask.rows, w);
    let sigma = source_sky_noise(frame, mask, &surface)?;
    let table = noise_table();
    let scale = if mask.hi > mask.lo {
        65535.0 / (mask.hi - mask.lo)
    } else {
        0.0
    };
    let to_u16 = |v: f32| ((v - mask.lo) * scale).round().clamp(0.0, 65535.0) as u16;

    let mut out = vec![0u16; w * h];
    let mut band = Vec::new();
    let mut row = vec![0f32; mask.cols];
    for y0 in (0..h).step_by(FILL_BAND) {
        let y1 = (y0 + FILL_BAND).min(h);
        frame.to_luma_f32_rows_into(y0, y1, &mut band)?;
        for y in y0..y1 {
            let sky_row = &mask.sky[(y / (BIN * BLOCK)).min(mask.rows - 1) * mask.cols..];
            surface.row(y, &mut row);
            let ybits = (y as u32).wrapping_mul(0x85EB_CA6B);
            let src = &band[(y - y0) * w..(y - y0 + 1) * w];
            let dst = &mut out[y * w..(y + 1) * w];
            for (x, (o, &v)) in dst.iter_mut().zip(src).enumerate() {
                *o = if sky_row[surface.x[x].block as usize] && v.is_finite() {
                    to_u16(v)
                } else {
                    let idx = ((surface.x[x].hash ^ ybits) >> 20) as usize;
                    to_u16(surface.at(&row, x) + sigma * table[idx])
                };
            }
        }
    }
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

#[cfg(test)]
mod tests {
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

    /// 1024×768 LumaF32: smooth sky with noise σ = 4; columns >= 512 get +600 plus a texture of
    /// 40-px-period sinusoids (amplitude 150 along each axis) and blobs of 3–8 px every 12 px
    fn textured_frame() -> Frame {
        let mut rng = Rng(1);
        f32_frame(1024, 768, |x, y| {
            let mut v = sky_level(x) + 4.0 * rng.gauss();
            if x >= 512 {
                let tau = std::f32::consts::TAU;
                v += 600.0
                    + 150.0 * (tau * x as f32 / 40.0).sin()
                    + 150.0 * (tau * y as f32 / 40.0).sin();
                let (i, j) = (x / 12, y / 12);
                let radius = 1.5 + ((i + j) % 6) as f32 / 2.0 + 1.0;
                let (dx, dy) = (
                    x as f32 - (i * 12 + 6) as f32,
                    y as f32 - (j * 12 + 6) as f32,
                );
                if dx * dx + dy * dy <= radius * radius {
                    v += 400.0;
                }
            }
            v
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
}
