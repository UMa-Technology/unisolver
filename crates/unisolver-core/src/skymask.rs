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
use crate::frame::{Frame, PixelData};
use crate::{CoreError, Result};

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

/// Smallest step of the frame's luma in source units: 1 for integer formats; for floats that
/// are 8-bit values scaled to 0..1, 1/255; otherwise 0. Noise below it is quantisation, and
/// the roughness threshold does not follow it any lower.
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
    let on_grid = |x: f32| {
        (0.0..=1.0).contains(&x) && {
            let s = x * 255.0;
            (s - s.round()).abs() < 1e-3
        }
    };
    let all = (0..h).all(|y| v[y * stride..y * stride + w].iter().all(|&x| on_grid(x)));
    if all {
        1.0 / 255.0
    } else {
        0.0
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
        for &v in &band {
            lo = lo.min(v);
            hi = hi.max(v);
        }
        for r in 0..BLOCK {
            let top = &band[2 * r * w..(2 * r + 1) * w];
            let bottom = &band[(2 * r + 1) * w..(2 * r + 2) * w];
            let out = &mut binned[(br * BLOCK + r) * bw..(br * BLOCK + r + 1) * bw];
            for (c, o) in out.iter_mut().enumerate() {
                *o = 0.25 * (top[2 * c] + top[2 * c + 1] + bottom[2 * c] + bottom[2 * c + 1]);
            }
        }
    }
    drop(band);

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

    /// Values k/255: an 8-bit image read as floats
    fn f32_from_u8(w: usize, h: usize) -> Frame {
        f32_frame(w, h, |x, y| ((x * 7 + y * 3) % 256) as f32 / 255.0)
    }

    /// Floats with no grid: uniform noise in 0..1
    fn f32_noise(w: usize, h: usize) -> Frame {
        let mut rng = Rng(7);
        f32_frame(w, h, |_, _| rng.uniform())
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
        assert_eq!(quantum(&f32_noise(8, 8)), 0.0);
    }
}
