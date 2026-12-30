//! FITS reader on fitsio-pure (pure Rust): the first image in the primary HDU or an image
//! extension, tile-compressed (.fz) included. 2D images and NAXIS3=3 planar RGB (read as
//! luminance); BITPIX 8 / 16 / 32 / 64 / −32 / −64 (+BZERO/BSCALE).
//! A bad header value becomes None; it never fails the load.
use super::{sane_f64, ImageMeta, SourceFormat};
use crate::{CoreError, Frame, PixelData, Result};
use fitsio_pure::hdu::{parse_fits, HduInfo};
use fitsio_pure::header::Card;
use fitsio_pure::image::{read_image_data, ImageData};
use fitsio_pure::value::Value;

/// Most pixels, all planes counted, decoded from a tile-compressed image. Its size is only a
/// header claim: unlike an uncompressed image, the file's length does not bound it.
const MAX_COMPRESSED_PIXELS: usize = 400_000_000;

pub fn read_fits_bytes(bytes: &[u8]) -> Result<(Frame, ImageMeta)> {
    if bytes.len() < 2880 || &bytes[0..6] != b"SIMPLE" {
        return Err(CoreError::InvalidInput(
            "not a FITS file (no SIMPLE)".into(),
        ));
    }
    let fits =
        parse_fits(bytes).map_err(|e| CoreError::InvalidInput(format!("bad FITS file: {e}")))?;

    // The primary image, else the first image extension (plain or tile-compressed)
    let (hdu, naxes) = fits
        .iter()
        .find_map(|hdu| match &hdu.info {
            HduInfo::Primary { naxes, .. } | HduInfo::Image { naxes, .. } if !naxes.is_empty() => {
                Some((hdu, naxes))
            }
            HduInfo::CompressedImage { znaxes, .. } => Some((hdu, znaxes)),
            _ => None,
        })
        .ok_or_else(|| {
            CoreError::InvalidInput("unsupported FITS NAXIS=0 (no image in any HDU)".into())
        })?;
    let primary = fits.primary();
    let cards = Keywords {
        image: &hdu.cards,
        primary: (!std::ptr::eq(hdu, primary)).then_some(primary.cards.as_slice()),
    };

    let naxis = naxes.len();
    // NAXIS3=3 is real-world colour FITS (planar RGB): read it as luminance
    let planes = match (naxis, naxes.get(2)) {
        (2, _) => 1usize,
        (3, Some(1)) => 1,
        (3, Some(3)) => 3,
        _ => {
            return Err(CoreError::InvalidInput(format!(
                "unsupported FITS NAXIS={naxis} (need 2D image or 3-plane RGB)"
            )))
        }
    };
    let width = Some(naxes[0])
        .filter(|&v| v > 0 && v < 1 << 20)
        .ok_or_else(|| CoreError::InvalidInput("bad NAXIS1".into()))? as u32;
    let height = Some(naxes[1])
        .filter(|&v| v > 0 && v < 1 << 20)
        .ok_or_else(|| CoreError::InvalidInput("bad NAXIS2".into()))? as u32;
    // BZERO/BSCALE describe the image's own data unit, never the primary's
    let bzero = cards.image_f("BZERO").unwrap_or(0.0);
    let bscale = cards.image_f("BSCALE").unwrap_or(1.0);

    let n = width as usize * height as usize;
    if matches!(hdu.info, HduInfo::CompressedImage { .. })
        && n.saturating_mul(planes) > MAX_COMPRESSED_PIXELS
    {
        return Err(CoreError::InvalidInput(format!(
            "FITS image too large: {width}x{height}x{planes}"
        )));
    }
    let raw = read_image_data(bytes, hdu)
        .map_err(|e| CoreError::InvalidInput(format!("bad FITS image data: {e}")))?;
    let bitpix = match &raw {
        ImageData::U8(_) => 8,
        ImageData::I16(_) => 16,
        ImageData::I32(_) => 32,
        ImageData::I64(_) => 64,
        ImageData::F32(_) => -32,
        ImageData::F64(_) => -64,
    };

    // ── Data → Frame (physical = BZERO + BSCALE·raw) ──
    // Three planes (planar RGB): read each sample as f64, then combine into luminance
    let sample_at = |i: usize| bzero + bscale * sample(&raw, i);
    if planes == 3 {
        let pixels = PixelData::LumaF32(
            (0..n)
                .map(|i| {
                    (0.2126 * sample_at(i)
                        + 0.7152 * sample_at(n + i)
                        + 0.0722 * sample_at(2 * n + i)) as f32
                })
                .collect(),
        );
        let meta = build_meta(&cards, width, height, bitpix);
        return Ok((
            Frame {
                width,
                height,
                row_stride_bytes: None,
                pixels,
            },
            meta,
        ));
    }
    let pixels = match raw {
        ImageData::U8(data) if bzero == 0.0 && bscale == 1.0 => PixelData::Luma8(data),
        // The u16 camera convention (BZERO=32768, BSCALE=1) maps straight to Luma16;
        // any other scaling goes through f32
        ImageData::I16(data) if bzero == 32768.0 && bscale == 1.0 => PixelData::Luma16(
            data.into_iter()
                .map(|v| (v as i32 + 32768) as u16)
                .collect(),
        ),
        raw => PixelData::LumaF32(physical(raw, bzero, bscale)),
    };

    let meta = build_meta(&cards, width, height, bitpix);
    Ok((
        Frame {
            width,
            height,
            row_stride_bytes: None,
            pixels,
        },
        meta,
    ))
}

/// One stored sample as f64, before BZERO/BSCALE
fn sample(raw: &ImageData, i: usize) -> f64 {
    match raw {
        ImageData::U8(v) => v[i] as f64,
        ImageData::I16(v) => v[i] as f64,
        ImageData::I32(v) => v[i] as f64,
        ImageData::I64(v) => v[i] as f64,
        ImageData::F32(v) => v[i] as f64,
        ImageData::F64(v) => v[i],
    }
}

/// Every sample as f32 after BZERO/BSCALE (computed in f64)
fn physical(raw: ImageData, bzero: f64, bscale: f64) -> Vec<f32> {
    let p = |v: f64| (bzero + bscale * v) as f32;
    match raw {
        ImageData::U8(v) => v.iter().map(|&x| p(x as f64)).collect(),
        ImageData::I16(v) => v.iter().map(|&x| p(x as f64)).collect(),
        ImageData::I32(v) => v.iter().map(|&x| p(x as f64)).collect(),
        ImageData::I64(v) => v.iter().map(|&x| p(x as f64)).collect(),
        ImageData::F32(v) => v.into_iter().map(|x| p(x as f64)).collect(),
        ImageData::F64(v) => v.iter().map(|&x| p(x)).collect(),
    }
}

/// Header keywords of the image HDU, then (for an image extension) of the primary HDU.
/// A repeated keyword takes its last value.
struct Keywords<'a> {
    image: &'a [Card],
    primary: Option<&'a [Card]>,
}

impl Keywords<'_> {
    fn find<'c>(cards: &'c [Card], key: &str) -> Option<&'c Value> {
        cards
            .iter()
            .rev()
            .find(|c| c.keyword_str() == key && c.value.is_some())?
            .value
            .as_ref()
    }

    fn get(&self, key: &str) -> Option<&Value> {
        Self::find(self.image, key).or_else(|| Self::find(self.primary?, key))
    }

    fn number(v: &Value) -> Option<f64> {
        match *v {
            Value::Integer(i) => Some(i as f64),
            Value::Float(f) => Some(f),
            _ => None,
        }
    }

    /// A number from the image HDU only
    fn image_f(&self, key: &str) -> Option<f64> {
        Self::find(self.image, key).and_then(Self::number)
    }

    fn get_i(&self, key: &str) -> Option<i64> {
        match self.get(key)? {
            Value::Integer(i) => Some(*i),
            _ => None,
        }
    }

    fn get_f(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Self::number)
    }

    /// Any value as text: strings trimmed, numbers and logicals as FITS writes them
    fn get_s(&self, key: &str) -> Option<String> {
        match self.get(key)? {
            Value::String(s) => Some(s.trim().to_string()),
            Value::Integer(i) => Some(i.to_string()),
            Value::Float(f) => Some(f.to_string()),
            Value::Logical(b) => Some(if *b { "T" } else { "F" }.to_string()),
            _ => None,
        }
        .filter(|s| !s.is_empty())
    }
}

/// Builds metadata; every value is sanitized and bad values are dropped, not reported.
fn build_meta(cards: &Keywords, width: u32, height: u32, bitpix: i32) -> ImageMeta {
    let get_i = |k: &str| cards.get_i(k);
    let get_f = |k: &str| cards.get_f(k);
    let get_s = |k: &str| cards.get_s(k);
    let exposure_s = sane_f64(
        get_f("EXPTIME").or_else(|| get_f("EXPOSURE")),
        1e-6,
        86_400.0,
    );
    ImageMeta {
        exposure_s,
        observation_unix_ms: super::header_time(
            get_s("DATE-AVG").as_deref(),
            get_s("DATE-OBS").as_deref(),
            exposure_s,
        ),
        focal_len_mm: sane_f64(get_f("FOCALLEN"), 1.0, 100_000.0),
        pixel_size_um: sane_f64(get_f("XPIXSZ").or_else(|| get_f("PIXSIZE1")), 0.5, 50.0),
        binning: get_i("XBINNING")
            .filter(|&b| (1..=16).contains(&b))
            .map(|b| b as u32),
        date_obs: get_s("DATE-OBS"),
        instrument: get_s("INSTRUME"),
        bayer_pattern: get_s("BAYERPAT"),
        pointing_deg: super::header_pointing(get_s),
        ..ImageMeta::bare(
            width,
            height,
            SourceFormat::Fits,
            bitpix.unsigned_abs() as u8,
        )
    }
}

#[cfg(test)]
pub(crate) fn synth_fits(
    bitpix: i32,
    w: u32,
    h: u32,
    extra_cards: &[&str],
    data: Vec<u8>,
) -> Vec<u8> {
    let mut cards: Vec<String> = vec![
        "SIMPLE  =                    T".into(),
        format!("BITPIX  = {bitpix:>20}"),
        "NAXIS   =                    2".into(),
        format!("NAXIS1  = {w:>20}"),
        format!("NAXIS2  = {h:>20}"),
    ];
    cards.extend(extra_cards.iter().map(|s| s.to_string()));
    cards.push("END".into());
    let mut out = Vec::new();
    for c in &cards {
        let mut b = c.as_bytes().to_vec();
        b.resize(80, b' ');
        out.extend(b);
    }
    while out.len() % 2880 != 0 {
        out.push(b' ');
    }
    out.extend(&data);
    while out.len() % 2880 != 0 {
        out.push(0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitpix16_bzero_roundtrip() {
        let data = vec![0x80, 0x00, 0x00, 0x00]; // big-endian i16: -32768, 0
        let f = synth_fits(16, 2, 1, &["BZERO   =                32768"], data);
        let (frame, meta) = read_fits_bytes(&f).unwrap();
        assert_eq!(meta.bit_depth, 16);
        assert_eq!(frame.to_luma_f32().unwrap(), vec![0.0, 32768.0]);
    }

    #[test]
    fn header_absence_is_not_an_error() {
        let (_, meta) = read_fits_bytes(&synth_fits(8, 2, 1, &[], vec![1, 2])).unwrap();
        assert!(meta.fov_hint_deg().is_none());
        assert!(meta.solve_hints().is_empty());
    }

    #[test]
    fn garbage_header_values_are_dropped_not_fatal() {
        let (_, meta) = read_fits_bytes(&synth_fits(
            8,
            2,
            1,
            &[
                "FOCALLEN=               -456.0",
                "XPIXSZ  =                  nan",
                "EXPTIME = 'oops'",
            ],
            vec![1, 2],
        ))
        .unwrap();
        assert!(meta.focal_len_mm.is_none());
        assert!(meta.pixel_size_um.is_none());
        assert!(meta.exposure_s.is_none());
        assert!(meta.fov_hint_deg().is_none());
    }

    #[test]
    fn hint_is_bounded_and_binning_doubles_candidates() {
        let (_, meta) = read_fits_bytes(&synth_fits(
            8,
            6248,
            2,
            &[
                "FOCALLEN=                456.0",
                "XPIXSZ  =                 3.76",
                "XBINNING=                    2",
            ],
            vec![0; 6248 * 2],
        ))
        .unwrap();
        let hints = meta.solve_hints();
        assert_eq!(hints.len(), 2, "hint + hint×binning");
        assert!(
            (hints[0].fov_deg - 2.95).abs() < 0.05,
            "{}",
            hints[0].fov_deg
        );
        assert!(
            (hints[1].fov_deg - 5.89).abs() < 0.1,
            "{}",
            hints[1].fov_deg
        );
        for h in &hints {
            assert!(
                (h.max_error_deg / h.fov_deg - 0.15).abs() < 0.01,
                "±15% tolerance"
            );
        }
        let (_, meta) = read_fits_bytes(&synth_fits(
            8,
            4,
            1,
            &[
                "FOCALLEN=                0.001",
                "XPIXSZ  =                 3.76",
            ],
            vec![0; 4],
        ))
        .unwrap();
        assert!(
            meta.fov_hint_deg().is_none(),
            "out-of-range hint must be dropped"
        );
    }

    #[test]
    fn observation_time_prefers_the_midpoint_then_start_plus_half_exposure() {
        let time = |cards: &[&str]| {
            read_fits_bytes(&synth_fits(8, 2, 1, cards, vec![1, 2]))
                .unwrap()
                .1
                .observation_unix_ms
        };
        // 2026-03-18T16:03:09.543Z, 600 s → midpoint 16:08:09.543
        let start = "DATE-OBS= '2026-03-18T16:03:09.5431999' / UTC";
        assert_eq!(
            time(&[start, "EXPTIME =                600.0"]),
            Some(1_773_849_789_543 + 300_000)
        );
        assert_eq!(time(&[start]), Some(1_773_849_789_543));
        assert_eq!(
            time(&[
                start,
                "EXPTIME =                600.0",
                "DATE-AVG= '2026-03-18T16:08:11.0769318'"
            ]),
            Some(1_773_850_091_076)
        );
        // A date alone or the old DD/MM/YY form gives no time (a wrong time is worse than none)
        assert_eq!(time(&["DATE-OBS= '2026-03-18'"]), None);
        assert_eq!(time(&["DATE-OBS= '18/03/26'"]), None);
        assert_eq!(time(&[]), None);
    }

    #[test]
    fn pointing_from_header_keywords() {
        let at = |cards: &[&str]| {
            read_fits_bytes(&synth_fits(8, 2, 1, cards, vec![1, 2]))
                .unwrap()
                .1
                .pointing_deg
        };
        let near = |p: Option<[f64; 2]>, ra: f64, dec: f64| {
            let p = p.unwrap_or_else(|| panic!("no pointing, want {ra} {dec}"));
            assert!(
                (p[0] - ra).abs() < 1e-4 && (p[1] - dec).abs() < 1e-4,
                "{p:?} vs {ra} {dec}"
            );
        };
        // Degrees, as acquisition software writes the mount position
        near(
            at(&[
                "RA      =     83.8220833333333",
                "DEC     =    -5.39111111111111",
            ]),
            83.82208,
            -5.39111,
        );
        // Sexagesimal target coordinates: RA in hours
        near(
            at(&["OBJCTRA = '05 35 17.300'", "OBJCTDEC= '-05 23 28.00'"]),
            83.82208,
            -5.39111,
        );
        // A negative declination keeps its sign on a zero degree field
        near(
            at(&["OBJCTRA = '00:30:00'", "OBJCTDEC= '-00:30:00'"]),
            7.5,
            -0.5,
        );
        // A plate solution's reference point, only on celestial axes
        near(
            at(&[
                "CTYPE1  = 'RA---TAN'",
                "CRVAL1  =               -10.0",
                "CRVAL2  =                45.0",
            ]),
            350.0,
            45.0,
        );
        assert!(at(&["CTYPE1  = 'GLON-TAN'", "CRVAL1  = 10.0", "CRVAL2  = 45.0"]).is_none());
        // RA/DEC come first; nonsense is dropped
        near(
            at(&[
                "RA      = 10.0",
                "DEC     = 20.0",
                "OBJCTRA = '05 35 17'",
                "OBJCTDEC= '-05 23 28'",
            ]),
            10.0,
            20.0,
        );
        assert!(at(&["RA      = 10.0", "DEC     = 95.0"]).is_none());
        assert!(at(&["OBJCTRA = '25 00 00'", "OBJCTDEC= '10 00 00'"]).is_none());
        assert!(at(&["OBJCTRA = '05 61 00'", "OBJCTDEC= '10 00 00'"]).is_none());
        assert!(at(&[]).is_none());
    }

    #[test]
    fn bitpix8_and_neg32_and_truncation() {
        let (frame, _) = read_fits_bytes(&synth_fits(8, 2, 1, &[], vec![7, 250])).unwrap();
        assert_eq!(frame.to_luma_f32().unwrap(), vec![7.0, 250.0]);
        let mut d = Vec::new();
        d.extend(1.5f32.to_be_bytes());
        d.extend(2.5f32.to_be_bytes());
        let (frame, _) = read_fits_bytes(&synth_fits(-32, 2, 1, &[], d)).unwrap();
        assert_eq!(frame.to_luma_f32().unwrap(), vec![1.5, 2.5]);
        let mut f = synth_fits(16, 100, 100, &[], vec![0; 10]);
        f.truncate(2880 + 10);
        assert!(read_fits_bytes(&f).is_err());
    }

    #[test]
    fn image_extension_bitpix32_with_primary_keywords() {
        use fitsio_pure::image_writer::ImageWriter;
        let exptime = Card::new("EXPTIME", Value::Float(30.0)).unwrap();
        let primary = ImageWriter::primary(Vec::new(), 8, &[], &[exptime])
            .unwrap()
            .finish()
            .unwrap();
        let mut ext = ImageWriter::image_extension(primary, 32, &[2, 1], &[]).unwrap();
        ext.write_samples(&[-5i32, 100_000]).unwrap();
        let (frame, meta) = read_fits_bytes(&ext.finish().unwrap()).unwrap();
        assert_eq!(frame.to_luma_f32().unwrap(), vec![-5.0, 100_000.0]);
        assert_eq!(meta.bit_depth, 32);
        assert_eq!(meta.exposure_s, Some(30.0));
    }

    /// A 64×64 RICE frame whose header is rewritten to claim `naxes`
    fn compressed_claiming(naxes: &[usize]) -> Vec<u8> {
        use fitsio_pure::compress::{compress_image_hdu, TileCompression};
        let mut real = naxes.to_vec();
        real[..2].fill(64);
        let pixels: Vec<i16> = (0..real.iter().product::<usize>())
            .map(|i| (i % 251) as i16)
            .collect();
        let mut f = synth_fits(8, 0, 0, &[], vec![]);
        f[160..240].copy_from_slice(format!("{:<80}", "NAXIS   =                    0").as_bytes());
        f.extend(compress_image_hdu(&real, &pixels, &TileCompression::rice(), &[]).unwrap());
        for (i, n) in naxes.iter().enumerate() {
            let key = format!("ZNAXIS{} ", i + 1);
            let at = f
                .chunks(80)
                .position(|c| c.starts_with(key.as_bytes()))
                .unwrap()
                * 80;
            f[at..at + 80].copy_from_slice(format!("{:<80}", format!("{key}= {n:>20}")).as_bytes());
        }
        f
    }

    #[test]
    fn compressed_header_claiming_a_huge_image_is_an_error() {
        let (frame, _) = read_fits_bytes(&compressed_claiming(&[64, 64])).unwrap();
        assert_eq!(frame.to_luma_f32().unwrap()[..3], [0.0, 1.0, 2.0]);
        // The last one is only over the limit with its three planes counted
        for naxes in [
            &[1_000_000, 1_000_000][..],
            &[20_001, 20_000],
            &[12_000, 12_000, 3],
        ] {
            match read_fits_bytes(&compressed_claiming(naxes)) {
                Err(CoreError::InvalidInput(e)) => assert!(e.contains("too large"), "{e}"),
                other => panic!("{naxes:?}: {:?}", other.map(|_| ())),
            }
        }
    }
}
