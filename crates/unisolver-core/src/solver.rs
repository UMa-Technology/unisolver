use crate::outcome::{geometry_from_solution, CentroidOut, SolveOutcome, SolveStatus, Timing};
use crate::{camera::CameraParams, coords, CoreError, Frame, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Instant;
use tetra3::{
    extract_centroids_fast, extract_centroids_from_raw, CentroidExtractionConfig,
    FastCentroidConfig, SolveConfig, SolverDatabase,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ExtractionOptions {
    Ccl {
        sigma_threshold: f32,
        max_centroids: usize,
    },
    Fast {
        sigma_threshold: f32,
        max_centroids: usize,
    },
}

/// Extraction profile: makes the assumption about the input material explicit.
/// The best σ threshold depends on it: compressed phone JPEGs need a high threshold to
/// suppress noise, clean sensors a low one to keep faint stars; one default cannot serve both.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ExtractionProfile {
    /// Adaptive: σ10 first, then σ5 on TooFew/NoMatch (reusing the profile retry).
    /// A density-based σ5 probe was tried and rejected: on 47 phone frames it cut the
    /// success rate from 44/47 to 34/47 (noise-limited frames and dense Milky Way fields
    /// have similar σ5 blob density). With format metadata, prefer
    /// `imageio::suggested_profile`.
    Auto,
    /// Phone and consumer compressed images (8-bit JPEG, camera previews). σ=10 was best
    /// on 47 phone frames (σ5: 27/47, σ10: 42/47); it suppresses JPEG noise.
    PhoneJpeg,
    /// Clean sensors (16-bit RAW/FITS, cooled astro cameras, synthetic data). σ=5, the
    /// classic detection threshold: narrow fields cannot afford to lose faint stars.
    CleanSensor,
    /// Fully custom (method and parameters from the caller; never retried with another profile).
    Custom(ExtractionOptions),
}

impl ExtractionProfile {
    /// Exact extraction parameters of this profile (blind solve of a single photo)
    pub fn resolve(&self) -> ExtractionOptions {
        match self {
            // Auto: σ10 first (same as PhoneJpeg); the fallback is alternate()
            Self::Auto => ExtractionOptions::Ccl {
                sigma_threshold: 10.0,
                max_centroids: 100,
            },
            Self::PhoneJpeg => ExtractionOptions::Ccl {
                sigma_threshold: 10.0,
                max_centroids: 100,
            },
            Self::CleanSensor => ExtractionOptions::Ccl {
                sigma_threshold: 5.0,
                max_centroids: 100,
            },
            Self::Custom(o) => o.clone(),
        }
    }

    /// The other profile for a retry: PhoneJpeg ↔ CleanSensor; Custom has none.
    pub fn alternate(&self) -> Option<ExtractionProfile> {
        match self {
            Self::Auto | Self::PhoneJpeg => Some(Self::CleanSensor),
            Self::CleanSensor => Some(Self::PhoneJpeg),
            Self::Custom(_) => None,
        }
    }
}

/// Result of solve_inner: (public outcome, raw solver output on success)
pub(crate) type SolveInner = (
    SolveOutcome,
    Option<(tetra3::Solution, Vec<tetra3::Centroid>)>,
);

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FovPreset {
    pub fov_deg: f32,
    pub max_error_deg: f32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FovAttempt {
    pub fov_deg: f32,
    pub status: SolveStatus,
    pub solve_ms: f32,
}

/// Approximate pointing for the narrow-field engine: a mount's position, or a header's RA/Dec.
/// A hint, never truth: when the search around it fails, the engine solves blind.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PointingHint {
    /// ICRS right ascension, degrees
    pub ra_deg: f64,
    /// ICRS declination, degrees
    pub dec_deg: f64,
    /// Search radius, degrees; None searches one FOV around it
    #[serde(default)]
    pub radius_deg: Option<f64>,
}

impl PointingHint {
    pub(crate) fn validate(&self) -> Result<()> {
        let ok = self.ra_deg.is_finite()
            && (-90.0..=90.0).contains(&self.dec_deg)
            && self
                .radius_deg
                .is_none_or(|r| r.is_finite() && r > 0.0 && r <= 180.0);
        if ok {
            Ok(())
        } else {
            Err(CoreError::InvalidInput(format!(
                "pointing_hint invalid: {self:?}"
            )))
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SolveOptions {
    /// The frame's FOV along its width, degrees. A single solve searches at it; a ladder
    /// replaces it rung by rung.
    pub fov_estimate_deg: f32,
    /// How far the FOV may be from `fov_estimate_deg`, degrees; None accepts any. A ladder
    /// replaces it rung by rung.
    pub fov_max_error_deg: Option<f32>,
    pub camera: Option<CameraParams>,
    /// [w,x,y,z]; Some(_) switches to tracking mode
    pub attitude_hint: Option<[f32; 4]>,
    pub hint_uncertainty_deg: f32,
    pub strict_hint: bool,
    pub extraction: ExtractionProfile,
    /// On a failed blind solve, re-extract with the other profile (PhoneJpeg ↔
    /// CleanSensor) and solve once more. Triggers: a single blind solve on TooFew or
    /// NoMatch; inside a FOV ladder on TooFew only (NoMatch more likely means a wrong
    /// FOV). Never for tracking (with a hint) or Custom. Worst case ≈ 2 × timeout_ms, plus the
    /// sky-mask fallback's re-solve when it runs (`sky_mask`): on a known FOV one more attempt
    /// (in a pool, one per covering tier), capped at 480 000 patterns and by `timeout_ms`; on a
    /// ladder its short search over up to three rungs, each pass (and its retry) capped by
    /// `timeout_ms`.
    ///
    /// The same switch governs the star-cores fallback, the last step of a failed blind solve
    /// of a field below 10°: up to six more extractions at rising thresholds (σ45 to σ1440),
    /// each followed by one short attempt (20 pattern stars) on the FOV, on each rung below 10°
    /// or, in a pool, on each narrow step of the plan. It answers stacked and stretched deep-sky
    /// frames, whose nebulosity and star halos pass the profiles' thresholds.
    pub retry_alternate_profile: bool,
    /// Ladders only: after the staged search fails, search every rung again with every
    /// centroid and the full timeout (the exhaustive search). Off by default, so frames
    /// without stars fail in about two seconds; turn it on when waiting beats missing.
    #[serde(default)]
    pub thorough: bool,
    pub match_threshold: f64,
    pub timeout_ms: Option<u64>,
    /// Observation time (Unix ms), reported back on the outcome for the solar-system layer
    /// and the horizontal grid. It does not change the solution. Camera frames: system clock;
    /// photos: EXIF.
    pub observation_unix_ms: Option<i64>,
    /// Advanced: observer ICRS velocity in km/s, to correct stellar aberration. The solution
    /// then gives the camera's physical pointing, up to 20″ from the J2000 catalog frame, and
    /// catalog positions projected through its WCS (annotation, grids, transforms) miss the
    /// stars by as much. Leave it unset for annotation and mount sync.
    pub observer_velocity_km_s: Option<[f64; 3]>,
    /// Ladders only: a 35 mm-equivalent focal length from metadata the caller read itself
    /// (EXIF through the platform, for HEIC and other formats the engine does not decode).
    /// Its FOV goes first as a hint (±15%) and the ladder still follows; ignored by single
    /// solves and when the FOV is known (camera or tracking).
    #[serde(default)]
    pub focal_length_35mm: Option<f32>,
    /// Wide frames only (≥ 20°, ≥ 30 matched stars): after the pinhole solve, fit the focal
    /// length and one radial distortion term to the matched stars and keep the result when it
    /// fits them better, so annotations follow the lens. Never when `camera` is given.
    /// Default on.
    #[serde(default = "default_true")]
    pub fit_lens: bool,
    /// Lost-in-space solves of wide fields (20° or more) only: re-measure the scale (focal
    /// length) from the brightest stars and keep it when they land closer to catalog stars. The
    /// upstream refinement keeps the scale its 4-star pattern measured, 1–3% off on wide
    /// frames. Never with `camera` or a tracking hint. Default on.
    #[serde(default = "default_true")]
    pub refine_scale: bool,
    /// Blind solves of wide fields (FOV 10° or more, no tracking hint): take the centroids cell
    /// by cell over the frame (8 square cells along the long side, each giving its brightest in
    /// turn) instead of the brightest overall, so a foreground lit by streetlights or windows
    /// cannot take every slot from the stars. The outcome's `centroids` are then in that order.
    /// Narrower fields, tracking and the narrow-field engine keep the brightest. Default on.
    #[serde(default = "default_true")]
    pub spread_wide: bool,
    /// Blind solves of wide frames only (ladder rungs of 50° or more, no `camera`, no tracking
    /// hint): when the whole frame fails, solve its centre (about 28° across) from the same
    /// detections, then carry that solve over the whole frame and fit the lens to its stars.
    /// Wide security and meteor cameras bend their edges too far for the full-frame match.
    /// Frames that solve on the whole frame never take it. Default on.
    #[serde(default = "default_true")]
    pub solve_centre: bool,
    /// Blind solves of wide fields (FOV 10° or more, no tracking hint) only: when every other
    /// step failed (the whole frame, the other extraction profile, the centre, and in a pool the
    /// narrow-field engine), map the frame's open sky by the roughness of 16-px blocks, paint the
    /// textured foreground (lit buildings, trees, walls) over with sky background and noise, and
    /// solve that frame once more with a short search. Ladders run the staged search's first two
    /// stages over their rungs of 10° or more (patterns from the 28 brightest on the first rung
    /// and the 24 brightest on the next two, no deep probe: a masked re-solve must not add more
    /// than half of a failing frame's time); a known FOV takes one attempt with every centroid,
    /// capped at 480 000 patterns rather than the whole `timeout_ms`. Frames that solve never
    /// take it, nor frames without both a foreground and open sky; `SolveOutcome::sky_masked`
    /// marks a solve from it. Default on.
    #[serde(default = "default_true")]
    pub sky_mask: bool,
    /// Pools with the narrow-field engine only: approximate pointing (a mount's position). File
    /// entries fill it from the header's RA/Dec when it is None. The tetra3 tiers never use it,
    /// and it changes no routing.
    #[serde(default)]
    pub pointing_hint: Option<PointingHint>,
    /// Pools with the narrow-field engine only: when the FOV is unknown, blind-solve once over
    /// the engine's range after every tetra3 tier failed. Off by default, so frames of unknown
    /// FOV (phones, frames without stars) fail as fast as without the engine.
    #[serde(default)]
    pub narrow_blind: bool,
    /// Pools with the narrow-field engine only: the most time (ms) it gets after the tetra3
    /// tiers failed, also capped by `timeout_ms`; 0 never runs it after them. Default 2000.
    #[serde(default = "default_narrow_fallback_ms")]
    pub narrow_fallback_ms: u64,
    /// A pool's automatic solve (`SolverPool::solve_auto`) only: `fov_estimate_deg` is the
    /// frame's FOV, within `fov_max_error_deg` (12% of it and at least 0.3° when unset), and the
    /// whole plan: that one rung on the tiers it reaches, with no header hint, no ladder and no
    /// sweep of the other tiers. A frame of another FOV fails. A wide tolerance states a range
    /// (2.75 with 2.25 is 0.5–5°). Unused with a calibrated camera or tracking, which make the
    /// FOV known themselves. Off by default: a pool then uses neither field.
    #[serde(default)]
    pub strict_fov: bool,
}

/// The refinements a solve runs after it succeeds
#[derive(Clone, Copy)]
pub(crate) struct Refine {
    pub scale: bool,
    pub lens: bool,
}

impl Refine {
    pub(crate) fn from_opts(opts: &SolveOptions) -> Self {
        Self {
            scale: opts.refine_scale && opts.camera.is_none() && opts.attitude_hint.is_none(),
            lens: opts.fit_lens && opts.camera.is_none(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_narrow_fallback_ms() -> u64 {
    2000
}

impl SolveOptions {
    pub fn new(fov_estimate_deg: f32) -> Self {
        Self {
            fov_estimate_deg,
            fov_max_error_deg: None,
            camera: None,
            attitude_hint: None,
            hint_uncertainty_deg: 3.0, // hand shake between consecutive long exposures
            strict_hint: false,
            // Phones are the default input; choose CleanSensor for astro cameras and RAW
            extraction: ExtractionProfile::PhoneJpeg,
            retry_alternate_profile: true,
            thorough: false,
            fit_lens: true,
            refine_scale: true,
            spread_wide: true,
            solve_centre: true,
            sky_mask: true,
            match_threshold: 1e-5,
            timeout_ms: Some(5000),
            observation_unix_ms: None,
            observer_velocity_km_s: None,
            focal_length_35mm: None,
            pointing_hint: None,
            narrow_blind: false,
            narrow_fallback_ms: default_narrow_fallback_ms(),
            strict_fov: false,
        }
    }
}

pub struct DbProperties {
    pub min_fov_deg: f32,
    pub max_fov_deg: f32,
    pub num_stars: usize,
    pub num_patterns: u32,
    pub star_max_magnitude: f32,
}

pub struct Solver {
    db: Arc<SolverDatabase>,
    /// Rayon pool for extraction. `Arc` so one pool serves every tier in a `SolverPool`;
    /// otherwise N tiers would start N×4 threads, which mobile devices cannot afford.
    pool: Arc<rayon::ThreadPool>,
}

/// Databases written by engines before tetra3 0.14 start with this magic
fn is_old_format(path: &str) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 8];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok_and(|_| &magic == b"UNISOLV2")
}

pub(crate) fn build_pool() -> Result<Arc<rayon::ThreadPool>> {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(4);
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .map(Arc::new)
        .map_err(|e| CoreError::InvalidInput(e.to_string()))
}

/// Translates `SolveOptions` into upstream's `SolveConfig` (FOV validity, camera model).
/// Single source of truth: the single-database path and `SolverPool` must build the same
/// config, or switching entry points would change the solve semantics.
pub(crate) fn build_solve_config(opts: &SolveOptions, w: u32, h: u32) -> Result<SolveConfig> {
    build_solve_config_with(opts, w, h, u32::MAX)
}

/// As [`build_solve_config`], with a cap on the centroids that form patterns (the staged
/// ladder search varies it per pass, see `search`).
pub(crate) fn build_solve_config_with(
    opts: &SolveOptions,
    w: u32,
    h: u32,
    pattern_stars: u32,
) -> Result<SolveConfig> {
    if !(opts.fov_estimate_deg.is_finite()
        && opts.fov_estimate_deg > 0.1
        && opts.fov_estimate_deg < 179.0)
    {
        return Err(CoreError::InvalidInput(format!(
            "fov_estimate_deg invalid: {}",
            opts.fov_estimate_deg
        )));
    }
    let camera = match &opts.camera {
        Some(c) => {
            c.validate(w, h)?;
            c.clone()
        }
        None => CameraParams::from_horizontal_fov(opts.fov_estimate_deg as f64, w, h)?,
    };
    Ok(SolveConfig {
        fov_max_error_rad: opts.fov_max_error_deg.map(|d| d.to_radians()),
        match_threshold: opts.match_threshold,
        solve_timeout_ms: opts.timeout_ms,
        attitude_hint: opts
            .attitude_hint
            .map(|a| numeris::Quaternion::new(a[0], a[1], a[2], a[3])),
        hint_uncertainty_rad: opts.hint_uncertainty_deg.to_radians(),
        strict_hint: opts.strict_hint,
        // Only on request: the time alone would move the WCS off the catalog frame
        observer_velocity_km_s: opts.observer_velocity_km_s,
        // Upstream 0.13 builds patterns from the brightest 24 centroids by default (tuned
        // for clean tracker frames). On phone frames the brightest often include hot
        // pixels, light-pollution blobs and trailed stars, pushing the true pattern out of
        // the top 24 (the 47-frame regression dropped 44 → 42 at 24). Single solves use
        // every centroid (max_centroids already bounds them); ladders stage the cap, see
        // `search`.
        pattern_checking_stars: pattern_stars,
        ..SolveConfig::with_camera_model(camera.to_tetra3(w, h)?)
    })
}

/// The solve config of one staged-search pass: its pattern-star cap and, for the probes, its
/// pattern budget (see `search`)
pub(crate) fn pass_config(
    opts: &SolveOptions,
    w: u32,
    h: u32,
    pass: &crate::search::Pass,
) -> Result<SolveConfig> {
    let mut cfg = build_solve_config_with(opts, w, h, pass.pattern_stars)?;
    if pass.max_patterns.is_some() {
        cfg.max_patterns_checked = pass.max_patterns;
    }
    Ok(cfg)
}

impl Solver {
    pub fn from_file(path: &str) -> Result<Self> {
        Self::from_file_with_pool(path, build_pool()?)
    }

    /// Opens a tetra3 database (format 2) memory-mapped: its pattern table stays on the file and
    /// pages in as solves touch it. Files from engines before tetra3 0.14 (`UNISOLV2`) are
    /// refused with a clear message.
    pub(crate) fn from_file_with_pool(path: &str, pool: Arc<rayon::ThreadPool>) -> Result<Self> {
        if is_old_format(path) {
            return Err(CoreError::InvalidInput(format!(
                "{path}: an old-format (UNISOLV2) database, which this engine no longer reads; \
                 download it again"
            )));
        }
        let db = SolverDatabase::open_mapped(path)?;
        Ok(Self {
            db: Arc::new(db),
            pool,
        })
    }

    pub(crate) fn from_db(db: Arc<SolverDatabase>) -> Result<Self> {
        Ok(Self {
            db,
            pool: build_pool()?,
        })
    }

    pub(crate) fn db(&self) -> &Arc<SolverDatabase> {
        &self.db
    }

    pub fn properties(&self) -> DbProperties {
        let p = &self.db.props;
        DbProperties {
            min_fov_deg: p.min_fov_rad.to_degrees(),
            max_fov_deg: p.max_fov_rad.to_degrees(),
            num_stars: self.db.star_catalog.len(),
            num_patterns: p.num_patterns,
            star_max_magnitude: p.star_max_magnitude,
        }
    }

    pub fn solve(&self, frame: &Frame, opts: &SolveOptions) -> Result<SolveOutcome> {
        let t_total = Instant::now();
        let (out, _) = self.solve_inner(frame, opts)?;
        if matches!(out.status, SolveStatus::Ok) {
            return Ok(out);
        }
        let out = self.solve_masked(frame, opts, out, t_total)?;
        if matches!(out.status, SolveStatus::Ok) {
            return Ok(out);
        }
        self.solve_cores(frame, opts, out, t_total)
    }

    /// The star-cores fallback (`cores`) of a single solve that failed with `failed`: when
    /// `opts` wants it at its FOV (the camera's, when one is given), one attempt per threshold.
    /// That solve when one solves; otherwise `failed`, its total time brought up to date.
    fn solve_cores(
        &self,
        frame: &Frame,
        opts: &SolveOptions,
        mut failed: SolveOutcome,
        t_total: Instant,
    ) -> Result<SolveOutcome> {
        let fov = match &opts.camera {
            Some(c) => c.horizontal_fov_deg(frame.width) as f32,
            None => opts.fov_estimate_deg,
        };
        if !crate::cores::wanted(opts, fov) {
            return Ok(failed);
        }
        let mut solved = None;
        crate::cores::search(frame, opts, &self.pool, |cores| {
            let out = self.solve_from_cores(cores, opts, frame.width, frame.height, t_total)?;
            let ok = matches!(out.status, SolveStatus::Ok);
            if ok {
                solved = Some(out);
            }
            Ok(ok)
        })?;
        Ok(match solved {
            Some(mut out) => {
                out.observation_unix_ms = opts.observation_unix_ms;
                out
            }
            None => {
                failed.timing.total_ms = t_total.elapsed().as_secs_f32() * 1000.0;
                failed
            }
        })
    }

    /// One attempt from a star-cores extraction (`cores`) at `o`'s FOV: patterns from its
    /// [`crate::cores::PATTERN_STARS`] brightest, matched at the fallback's tolerance. A solve
    /// is marked `extraction_retried`.
    pub(crate) fn solve_from_cores(
        &self,
        cores: &Extraction,
        o: &SolveOptions,
        w: u32,
        h: u32,
        t_total: Instant,
    ) -> Result<SolveOutcome> {
        let mut cfg = build_solve_config_with(o, w, h, crate::cores::PATTERN_STARS)?;
        cfg.match_max_error = Some(crate::cores::MATCH_MAX_ERROR);
        let (mut out, _) =
            self.solve_picked(cores, o, &cfg, w, h, t_total, Refine::from_opts(o))?;
        out.extraction_retried = matches!(out.status, SolveStatus::Ok);
        Ok(out)
    }

    /// The sky-mask fallback (`SolveOptions::sky_mask`) of a single solve that failed with
    /// `failed`: when `opts` wants it at its FOV (the camera's, when one is given) and the frame
    /// has a foreground to mask, one attempt on the masked frame with every centroid, capped at
    /// [`crate::search::HINTED_PROBE_PATTERNS`] patterns rather than the whole `timeout_ms`
    /// ([`crate::search::known_fov_fallback`]). That solve when it solves; otherwise `failed`,
    /// its total time brought up to date.
    fn solve_masked(
        &self,
        frame: &Frame,
        opts: &SolveOptions,
        mut failed: SolveOutcome,
        t_total: Instant,
    ) -> Result<SolveOutcome> {
        let fov = match &opts.camera {
            Some(c) => c.horizontal_fov_deg(frame.width) as f32,
            None => opts.fov_estimate_deg,
        };
        if !crate::skymask::wanted(opts, fov) {
            return Ok(failed);
        }
        let masked = self.pool.install(|| crate::skymask::masked_frame(frame))?;
        #[cfg(test)]
        crate::skymask::probe::MAPPED_MS.set(Some(t_total.elapsed().as_secs_f32() * 1000.0));
        if let Some(masked) = masked {
            let pass = crate::search::known_fov_fallback(opts.timeout_ms);
            let cfg = pass_config(opts, frame.width, frame.height, &pass)?;
            #[cfg(test)]
            crate::skymask::probe::BUDGET.set(Some(crate::skymask::probe::budget(&cfg)));
            let (mut out, _) = self.extract_and_solve(
                &masked,
                &opts.extraction.resolve(),
                opts,
                &cfg,
                t_total,
                Refine::from_opts(opts),
            )?;
            if matches!(out.status, SolveStatus::Ok) {
                out.sky_masked = true;
                out.observation_unix_ms = opts.observation_unix_ms;
                return Ok(out);
            }
        }
        failed.timing.total_ms = t_total.elapsed().as_secs_f32() * 1000.0;
        Ok(failed)
    }

    /// On success the second item carries the raw (Solution, centre-origin centroids), used internally by calibration.
    pub(crate) fn solve_inner(&self, frame: &Frame, opts: &SolveOptions) -> Result<SolveInner> {
        // Single blind solve: NoMatch may also retry (the FOV is trusted, so extraction is the likelier culprit)
        self.solve_inner_with(frame, opts, true)
    }

    /// retry_on_nomatch=false is for FOV ladders: there NoMatch more likely means a wrong
    /// FOV, and only TooFew (σ clearly too high, and fast to fail) is worth a retry.
    pub(crate) fn solve_inner_with(
        &self,
        frame: &Frame,
        opts: &SolveOptions,
        retry_on_nomatch: bool,
    ) -> Result<SolveInner> {
        let t_total = Instant::now();
        let (w, h) = (frame.width, frame.height);
        let cfg = build_solve_config(opts, w, h)?;

        let refine = Refine::from_opts(opts);
        let (mut out, mut raw) = self.extract_and_solve(
            frame,
            &opts.extraction.resolve(),
            opts,
            &cfg,
            t_total,
            refine,
        )?;

        // Profile retry: the fallback when the material guess was wrong. Triggers: see the field docs.
        let trigger = matches!(out.status, SolveStatus::TooFew)
            || (retry_on_nomatch && matches!(out.status, SolveStatus::NoMatch));
        if trigger && opts.retry_alternate_profile && opts.attitude_hint.is_none() {
            if let Some(alt) = opts.extraction.alternate() {
                let (out2, raw2) =
                    self.extract_and_solve(frame, &alt.resolve(), opts, &cfg, t_total, refine)?;
                if matches!(out2.status, SolveStatus::Ok) {
                    let mut out2 = out2;
                    out2.extraction_retried = true;
                    out2.observation_unix_ms = opts.observation_unix_ms;
                    return Ok((out2, raw2));
                }
                // The retry failed too: keep the first result (its status reflects the
                // original profile) and only record that a retry happened
                out.extraction_retried = true;
                out.timing.total_ms = t_total.elapsed().as_secs_f32() * 1000.0;
                let _ = raw2;
            }
        }
        let _ = &mut raw;
        out.observation_unix_ms = opts.observation_unix_ms;
        Ok((out, raw))
    }

    /// One extraction plus solve, from the list `opts` takes (`Extraction::pick`).
    /// extract_ms/solve_ms belong to this attempt; total_ms counts from t_total.
    fn extract_and_solve(
        &self,
        frame: &Frame,
        extraction: &ExtractionOptions,
        opts: &SolveOptions,
        cfg: &SolveConfig,
        t_total: Instant,
        refine: Refine,
    ) -> Result<SolveInner> {
        let e = extract_frame(frame, extraction, &self.pool)?;
        self.solve_picked(&e, opts, cfg, frame.width, frame.height, t_total, refine)
    }

    /// Solves from the list of `extraction` that `opts` takes (`Extraction::pick`), as
    /// [`Self::solve_extracted`]; a wide solve whose lens bends further than `lens` can fit is
    /// then carried over the frame again with a lens grown from its centre (`center::regrow`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn solve_picked(
        &self,
        extraction: &Extraction,
        opts: &SolveOptions,
        cfg: &SolveConfig,
        w: u32,
        h: u32,
        t_total: Instant,
        refine: Refine,
    ) -> Result<SolveInner> {
        let picked = extraction.pick(opts, w);
        let inner = self.solve_extracted(picked, cfg, w, h, t_total, refine)?;
        Ok(crate::center::regrow(
            &self.db, inner, extraction, picked, cfg, w, h, refine, t_total,
        ))
    }

    /// Solves once from already-extracted centroids. **Extraction does not depend on the
    /// database**, so `SolverPool` extracts once and reuses it across tiers (a cross-tier
    /// ladder can have a dozen rungs; extracting a 26 Mpx frame takes seconds). A solve is then
    /// refined as `refine` asks: its scale (`scale`), then a lens fitted to its stars (`lens`).
    pub(crate) fn solve_extracted(
        &self,
        ext: &Extracted,
        cfg: &SolveConfig,
        w: u32,
        h: u32,
        t_total: Instant,
        refine: Refine,
    ) -> Result<SolveInner> {
        let t_solve = Instant::now();
        let result = self
            .db
            .solve_from_centroids(&ext.centroids, cfg)
            .map(|sol| {
                let g = geometry_from_solution(&sol, w, h, &ext.topleft);
                let mut best = (sol, g);
                if refine.scale {
                    if let Some(r) =
                        crate::scale::refine(&self.db, ext, cfg, w, h, &best.0, &best.1)
                    {
                        best = r;
                    }
                }
                if refine.lens {
                    if let Some(r) = crate::lens::refine(&self.db, ext, cfg, w, h, &best.0, &best.1)
                    {
                        best = r;
                    }
                }
                best
            });
        let solve_ms = t_solve.elapsed().as_secs_f32() * 1000.0;
        let timing = Timing {
            extract_ms: ext.extract_ms,
            solve_ms,
            total_ms: t_total.elapsed().as_secs_f32() * 1000.0,
        };

        match result {
            Ok((sol, geometry)) => Ok((
                SolveOutcome {
                    status: SolveStatus::Ok,
                    solution: Some(geometry),
                    centroids: ext.topleft.clone(),
                    timing,
                    extraction_retried: false,
                    median_elongation: ext.median_elongation,
                    observation_unix_ms: None,
                    observer: None,
                    sky_masked: false,
                },
                Some((sol, ext.centroids.clone())),
            )),
            Err(f) => {
                let status = match f.status {
                    tetra3::SolveStatus::NoMatch => SolveStatus::NoMatch,
                    tetra3::SolveStatus::Timeout => SolveStatus::Timeout,
                    tetra3::SolveStatus::TooFew => SolveStatus::TooFew,
                    tetra3::SolveStatus::InvalidConfig => {
                        return Err(CoreError::InvalidInput(
                            "upstream rejected SolveConfig (InvalidConfig) — core validation gap"
                                .into(),
                        ));
                    }
                };
                Ok((
                    SolveOutcome {
                        status,
                        solution: None,
                        centroids: ext.topleft.clone(),
                        timing,
                        extraction_retried: false,
                        median_elongation: ext.median_elongation,
                        observation_unix_ms: None,
                        observer: None,
                        sky_masked: false,
                    },
                    None,
                ))
            }
        }
    }
}

/// One list of a frame's centroids: upstream centroids (centre origin, for the solver), public
/// centroids (top-left origin), shape diagnostics and the extraction's time.
pub(crate) struct Extracted {
    pub centroids: Vec<tetra3::Centroid>,
    pub topleft: Vec<CentroidOut>,
    pub median_elongation: Option<f32>,
    pub extract_ms: f32,
}

impl Extracted {
    pub(crate) fn new(centroids: Vec<tetra3::Centroid>, w: u32, h: u32, extract_ms: f32) -> Self {
        let topleft: Vec<CentroidOut> = centroids
            .iter()
            .map(|c| {
                let (x, y) = coords::center_to_topleft(c.x as f64, c.y as f64, w, h);
                CentroidOut {
                    x,
                    y,
                    mass: c.mass,
                    elongation: c.cov.as_ref().map(crate::outcome::elongation_of),
                }
            })
            .collect();
        let median_elongation = crate::outcome::median_elongation(&topleft);
        Self {
            centroids,
            topleft,
            median_elongation,
            extract_ms,
        }
    }
}

/// One extraction of a frame, as the two lists solves take: the brightest (narrow fields,
/// tracking, the narrow-field engine) and the same detections spread over the frame (blind
/// solves of wide fields, see `spread`). Depends only on (luma, extraction options).
pub(crate) struct Extraction {
    pub brightest: Extracted,
    /// None for the fast extraction, which only tracking uses
    pub spread: Option<Extracted>,
    /// Every detection (centre origin, brightest first), for the centre's solve (`center`);
    /// None for the fast extraction
    pub all: Option<Vec<tetra3::Centroid>>,
}

impl Extraction {
    /// The list a solve with `opts` on a frame `width` pixels wide takes (`spread::applies`)
    pub(crate) fn pick(&self, opts: &SolveOptions, width: u32) -> &Extracted {
        match &self.spread {
            Some(s) if crate::spread::applies(opts, width) => s,
            _ => &self.brightest,
        }
    }
}

/// Extractions of one frame, one per set of resolved extraction options: extraction does
/// not depend on the database or the FOV, so ladders and pools reuse it across attempts.
#[derive(Default)]
pub(crate) struct ExtractCache {
    entries: Vec<(ExtractionOptions, Arc<Extraction>)>,
}

impl ExtractCache {
    pub(crate) fn get(
        &mut self,
        frame: &Frame,
        opts: &ExtractionOptions,
        rayon_pool: &rayon::ThreadPool,
    ) -> Result<Arc<Extraction>> {
        if let Some((_, e)) = self.entries.iter().find(|(k, _)| k == opts) {
            return Ok(e.clone());
        }
        let e = Arc::new(extract_frame(frame, opts, rayon_pool)?);
        self.entries.push((opts.clone(), e.clone()));
        Ok(e)
    }

    /// The extraction whose brightest list is the longest so far (extracting with `primary`
    /// when there is none yet), and whether it came from other options than `primary`
    #[cfg(feature = "narrow")]
    pub(crate) fn richest(
        &mut self,
        frame: &Frame,
        primary: &ExtractionOptions,
        rayon_pool: &rayon::ThreadPool,
    ) -> Result<(Arc<Extraction>, bool)> {
        match self
            .entries
            .iter()
            .max_by_key(|(_, e)| e.brightest.topleft.len())
        {
            Some((opts, e)) => Ok((e.clone(), opts != primary)),
            None => Ok((self.get(frame, primary, rayon_pool)?, false)),
        }
    }

    /// Extractions performed so far
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Extracts a frame; rayon parallelism stays inside the given pool (≤ 4 threads). The
/// luminance is converted here, per extraction, rather than held for a whole ladder; frames
/// above [`crate::bands::BANDED_ABOVE_PX`] take the banded path and never exist as
/// full-frame f32. The connected-component extraction keeps every detection: its brightest
/// `max_centroids` are the brightest list, exactly as before, and `spread::select` picks the
/// spread list from all of them.
pub(crate) fn extract_frame(
    frame: &Frame,
    extraction: &ExtractionOptions,
    rayon_pool: &rayon::ThreadPool,
) -> Result<Extraction> {
    type Lists = (
        Vec<tetra3::Centroid>,
        Option<(Vec<tetra3::Centroid>, Vec<tetra3::Centroid>)>,
    );
    let (w, h) = (frame.width, frame.height);
    let t_ex = Instant::now();
    let (brightest, spread) = rayon_pool.install(|| -> Result<Lists> {
        Ok(match extraction {
            ExtractionOptions::Ccl {
                sigma_threshold,
                max_centroids,
            } => {
                let cfg = CentroidExtractionConfig {
                    sigma_threshold: *sigma_threshold,
                    max_centroids: Some(*max_centroids),
                    ..Default::default()
                };
                let (brightest, all) =
                    if (w as usize) * (h as usize) > crate::bands::BANDED_ABOVE_PX {
                        crate::bands::extract(frame, &cfg)?
                    } else {
                        let all = extract_centroids_from_raw(
                            &frame.to_luma_f32()?,
                            w,
                            h,
                            &CentroidExtractionConfig {
                                max_centroids: None,
                                ..cfg
                            },
                        )?
                        .centroids;
                        (all[..all.len().min(*max_centroids)].to_vec(), all)
                    };
                let spread = crate::spread::select(&all, w, h, *max_centroids);
                (brightest, Some((spread, all)))
            }
            ExtractionOptions::Fast {
                sigma_threshold,
                max_centroids,
            } => (
                extract_centroids_fast(
                    &frame.to_luma_f32()?,
                    w,
                    h,
                    &FastCentroidConfig {
                        sigma_threshold: *sigma_threshold,
                        max_centroids: Some(*max_centroids),
                        ..Default::default()
                    },
                )?
                .centroids,
                None,
            ),
        })
    })?;
    let extract_ms = t_ex.elapsed().as_secs_f32() * 1000.0;
    let (spread, all) = spread.unzip();
    Ok(Extraction {
        brightest: Extracted::new(brightest, w, h, extract_ms),
        spread: spread.map(|s| Extracted::new(s, w, h, extract_ms)),
        all,
    })
}

impl Solver {
    /// Photos with an unknown FOV: blind-solve rung by rung, stopping at the first Ok.
    /// With a calibrated camera call solve() instead, so base.camera must be None.
    pub fn solve_with_fov_presets(
        &self,
        frame: &Frame,
        base: &SolveOptions,
        presets: &[FovPreset],
    ) -> Result<(SolveOutcome, Vec<FovAttempt>)> {
        if presets.is_empty() {
            return Err(CoreError::InvalidInput("presets must not be empty".into()));
        }
        if base.camera.is_some() {
            return Err(CoreError::InvalidInput(
                "solve_with_fov_presets is for unknown-FOV frames; a calibrated camera should call solve()".into(),
            ));
        }
        // Clamped to the database's range, see `rungs_for_database`
        let props = self.properties();
        let hinted = with_focal_hint(base, frame.width, frame.height, presets);
        let presets = rungs_for_database(&hinted, props.min_fov_deg, props.max_fov_deg);
        let informed = first_rung_informed(&presets, frame.width, frame.height);
        // Staged search over the rungs (see `search`), extracting once
        let t_total = Instant::now();
        let (w, h) = (frame.width, frame.height);
        let mut cache = ExtractCache::default();
        let mut attempts = Vec::new();
        let mut last: Option<SolveOutcome> = None;
        let passes =
            crate::search::schedule(presets.len(), base.timeout_ms, base.thorough, informed);
        crate::search::run(&passes, |pass, first| {
            let p = presets[pass.rung];
            let out = self.solve_rung(frame, base, p, pass, first, &mut cache, t_total)?;
            attempts.push(FovAttempt {
                fov_deg: p.fov_deg,
                status: out.status,
                solve_ms: out.timing.solve_ms,
            });
            let ok = matches!(out.status, SolveStatus::Ok);
            last = Some(out);
            Ok(ok)
        })?;
        if !last
            .as_ref()
            .is_some_and(|o| matches!(o.status, SolveStatus::Ok))
            && crate::center::applies(base)
        {
            // From the ladder before its clamp to the database: a 70° rung beyond its range
            // still has a centre within it
            let rungs: Vec<crate::center::Rung> = crate::center::rungs(&hinted, w, h)
                .into_iter()
                .filter(|r| {
                    crate::pool::covers((props.min_fov_deg, props.max_fov_deg), r.crop.fov_deg)
                })
                .collect();
            let passes =
                crate::search::schedule(rungs.len(), base.timeout_ms, base.thorough, false);
            crate::search::run(&passes, |pass, first| {
                let r = rungs[pass.rung];
                let out = self.solve_centre(frame, base, &r, pass, first, &mut cache, t_total)?;
                attempts.push(FovAttempt {
                    fov_deg: r.full.fov_deg,
                    status: out.status,
                    solve_ms: out.timing.solve_ms,
                });
                let ok = matches!(out.status, SolveStatus::Ok);
                if ok || last.is_none() {
                    last = Some(out);
                }
                Ok(ok)
            })?;
        }
        if !last
            .as_ref()
            .is_some_and(|o| matches!(o.status, SolveStatus::Ok))
        {
            self.solve_masked_ladder(frame, base, &presets, t_total, &mut attempts, &mut last)?;
        }
        if !last
            .as_ref()
            .is_some_and(|o| matches!(o.status, SolveStatus::Ok))
        {
            self.solve_cores_ladder(frame, base, &presets, t_total, &mut attempts, &mut last)?;
        }
        let mut out = last.expect("presets non-empty");
        out.observation_unix_ms = base.observation_unix_ms;
        Ok((out, attempts))
    }
}

impl Solver {
    /// One pass of a ladder at rung `p`, with the profile retry on the rung's first visit
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn solve_rung(
        &self,
        frame: &Frame,
        base: &SolveOptions,
        p: FovPreset,
        pass: &crate::search::Pass,
        first: bool,
        cache: &mut ExtractCache,
        t_total: Instant,
    ) -> Result<SolveOutcome> {
        let (w, h) = (frame.width, frame.height);
        let mut o = base.clone();
        o.fov_estimate_deg = p.fov_deg;
        o.fov_max_error_deg = Some(p.max_error_deg);
        o.timeout_ms = pass.timeout_ms;
        let cfg = pass_config(&o, w, h, pass)?;
        let ext = cache.get(frame, &o.extraction.resolve(), &self.pool)?;
        let refine = Refine::from_opts(&o);
        let (mut out, _) = self.solve_picked(&ext, &o, &cfg, w, h, t_total, refine)?;
        // Profile retry, once per rung and only on TooFew: inside a ladder NoMatch more
        // likely means a wrong FOV
        if first
            && matches!(out.status, SolveStatus::TooFew)
            && o.retry_alternate_profile
            && o.attitude_hint.is_none()
        {
            if let Some(alt) = o.extraction.alternate() {
                let ext2 = cache.get(frame, &alt.resolve(), &self.pool)?;
                let (out2, _) = self.solve_picked(&ext2, &o, &cfg, w, h, t_total, refine)?;
                if matches!(out2.status, SolveStatus::Ok) {
                    out = out2;
                }
                out.extraction_retried = true;
                out.timing.total_ms = t_total.elapsed().as_secs_f32() * 1000.0;
            }
        }
        Ok(out)
    }

    /// The sky-mask fallback (`SolveOptions::sky_mask`) of a ladder whose every step failed: the
    /// short search (`search::fallback_schedule`) over its rungs of 10° or more, in their order,
    /// on the masked frame, each pass as the ladder runs it (`solve_rung`). Its attempts are added
    /// to `attempts`, and a solve replaces `last`; otherwise `last` keeps the ladder's failure,
    /// its total time brought up to date.
    fn solve_masked_ladder(
        &self,
        frame: &Frame,
        base: &SolveOptions,
        presets: &[FovPreset],
        t_total: Instant,
        attempts: &mut Vec<FovAttempt>,
        last: &mut Option<SolveOutcome>,
    ) -> Result<()> {
        let wide: Vec<FovPreset> = presets
            .iter()
            .filter(|p| p.fov_deg >= crate::spread::MIN_FOV_DEG)
            .copied()
            .collect();
        if !wide
            .first()
            .is_some_and(|p| crate::skymask::wanted(base, p.fov_deg))
        {
            return Ok(());
        }
        let solved = match self.pool.install(|| crate::skymask::masked_frame(frame))? {
            Some(masked) => {
                let passes = crate::search::fallback_schedule(wide.len(), base.timeout_ms);
                let mut cache = ExtractCache::default();
                crate::search::run(&passes, |pass, first| {
                    let p = wide[pass.rung];
                    let mut out =
                        self.solve_rung(&masked, base, p, pass, first, &mut cache, t_total)?;
                    attempts.push(FovAttempt {
                        fov_deg: p.fov_deg,
                        status: out.status,
                        solve_ms: out.timing.solve_ms,
                    });
                    let ok = matches!(out.status, SolveStatus::Ok);
                    if ok {
                        out.sky_masked = true;
                        *last = Some(out);
                    }
                    Ok(ok)
                })?
            }
            None => false,
        };
        if !solved {
            if let Some(o) = last.as_mut() {
                o.timing.total_ms = t_total.elapsed().as_secs_f32() * 1000.0;
            }
        }
        Ok(())
    }

    /// The star-cores fallback (`cores`) of a ladder whose every step failed: at each threshold,
    /// one attempt on each of its rungs below 10°, in their order. Its attempts are added to
    /// `attempts`, and a solve replaces `last`; otherwise `last` keeps the ladder's failure, its
    /// total time brought up to date.
    fn solve_cores_ladder(
        &self,
        frame: &Frame,
        base: &SolveOptions,
        presets: &[FovPreset],
        t_total: Instant,
        attempts: &mut Vec<FovAttempt>,
        last: &mut Option<SolveOutcome>,
    ) -> Result<()> {
        let narrow: Vec<FovPreset> = presets
            .iter()
            .filter(|p| p.fov_deg < crate::spread::MIN_FOV_DEG)
            .copied()
            .collect();
        if !narrow
            .first()
            .is_some_and(|p| crate::cores::wanted(base, p.fov_deg))
        {
            return Ok(());
        }
        let mut solved = false;
        crate::cores::search(frame, base, &self.pool, |cores| {
            let outcomes = crate::cores::attempt_all(&narrow, &self.pool, |p| {
                let mut o = base.clone();
                o.fov_estimate_deg = p.fov_deg;
                o.fov_max_error_deg = Some(p.max_error_deg);
                self.solve_from_cores(cores, &o, frame.width, frame.height, t_total)
            })?;
            for (p, out) in narrow.iter().zip(outcomes) {
                attempts.push(FovAttempt {
                    fov_deg: p.fov_deg,
                    status: out.status,
                    solve_ms: out.timing.solve_ms,
                });
                if matches!(out.status, SolveStatus::Ok) {
                    *last = Some(out);
                    solved = true;
                }
            }
            Ok(solved)
        })?;
        if !solved {
            if let Some(o) = last.as_mut() {
                o.timing.total_ms = t_total.elapsed().as_secs_f32() * 1000.0;
            }
        }
        Ok(())
    }

    /// One pass of the centre's solve (`center`) for the full-frame rung `rung` stands for,
    /// with the profile retry on its first visit as the ladders have it (on TooFew only)
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn solve_centre(
        &self,
        frame: &Frame,
        base: &SolveOptions,
        rung: &crate::center::Rung,
        pass: &crate::search::Pass,
        first: bool,
        cache: &mut ExtractCache,
        t_total: Instant,
    ) -> Result<SolveOutcome> {
        let (w, h) = (frame.width, frame.height);
        let mut o = base.clone();
        o.fov_estimate_deg = rung.crop.fov_deg;
        o.fov_max_error_deg = Some(rung.crop.max_error_deg);
        o.timeout_ms = pass.timeout_ms;
        let cfg = pass_config(&o, rung.width, rung.height, pass)?;
        let refine = Refine::from_opts(&o);
        // The whole frame's list is the one a blind solve at the full rung takes
        let mut full_o = base.clone();
        full_o.fov_estimate_deg = rung.full.fov_deg;
        let mut try_with = |profile: &ExtractionProfile| -> Result<SolveOutcome> {
            let ext = cache.get(frame, &profile.resolve(), &self.pool)?;
            let centre = crate::center::crop(&ext, rung, &o);
            let full = crate::center::whole_frame(&ext, w, h, ext.pick(&full_o, w));
            crate::center::attempt(
                &self.db,
                &centre,
                &full,
                ext.all.as_deref().unwrap_or_default(),
                &cfg,
                w,
                h,
                refine,
                t_total,
            )
        };
        let mut out = try_with(&o.extraction)?;
        if first && matches!(out.status, SolveStatus::TooFew) && o.retry_alternate_profile {
            if let Some(alt) = o.extraction.alternate() {
                let out2 = try_with(&alt)?;
                if matches!(out2.status, SolveStatus::Ok) {
                    out = out2;
                }
                out.extraction_retried = true;
            }
        }
        out.timing.total_ms = t_total.elapsed().as_secs_f32() * 1000.0;
        Ok(out)
    }
}

/// Fallback ladder over the database range: from max × 0.75 down to min. A 0.75 step
/// with ±20% tolerance leaves no gaps (rung f covers [0.8f, 1.2f]; 0.75f reaches 0.9f).
pub(crate) fn db_range_ladder(min_fov_deg: f32, max_fov_deg: f32) -> Vec<FovPreset> {
    let mut v = Vec::new();
    let mut f = max_fov_deg;
    while f > min_fov_deg {
        v.push(FovPreset {
            fov_deg: f,
            max_error_deg: (f * 0.2).max(0.5),
        });
        f *= 0.75;
    }
    v.push(FovPreset {
        fov_deg: min_fov_deg,
        max_error_deg: (min_fov_deg * 0.2).max(0.5),
    });
    v
}

/// The rungs of a database's range sweep (`db_range_ladder`) whose tolerance reaches `fov_deg`,
/// closest first. A rung outside the database's range is not dropped when its sweep reaches it:
/// an upright 0.72° frame lies below the 1–2.5° database's 0.8° but within its 1° ± 0.5° rung.
pub(crate) fn range_rungs_reaching(
    min_fov_deg: f32,
    max_fov_deg: f32,
    fov_deg: f32,
) -> Vec<FovPreset> {
    let mut v: Vec<FovPreset> = db_range_ladder(min_fov_deg, max_fov_deg)
        .into_iter()
        .filter(|r| (r.fov_deg - fov_deg).abs() <= r.max_error_deg)
        .collect();
    v.sort_by(|a, b| {
        (a.fov_deg - fov_deg)
            .abs()
            .total_cmp(&(b.fov_deg - fov_deg).abs())
    });
    v
}

/// Ultra-wide lenses (12–14 mm equivalent) span 100–120° across a 4:3 frame, above every
/// database's range tolerance, yet the 10–80° database solves them from a close FOV (a 103°
/// frame from rungs at 100° and 110°, not 95° or 115°). So a rung there is still tried on a
/// database whose maximum it is within 1.5× of, which only the wide one is.
pub(crate) fn ultra_wide_reach(max_fov_deg: f32, fov_deg: f32) -> bool {
    fov_deg > 100.0 && fov_deg <= 120.0 && fov_deg <= max_fov_deg * 1.5
}

/// The rungs one database tries for `presets`. Rungs outside its range always fail (pattern
/// scales are not in it) and each burns a full timeout on large databases (70/55/42° against a
/// 2.5–12° database: three rungs × 4 s wasted), so they are clamped to the range (with
/// tolerance: edge frames can solve from neighbouring scales). A rung outside it that the range
/// sweep reaches takes those sweep rungs in its place, so a header hint just below the range is
/// tried first rather than last. When no rung was in range, the prior ladder does not match the
/// database at all, and the database's own range is swept (after any rungs moved up). An
/// ultra-wide rung above the range stays where it is (`ultra_wide_reach`).
pub(crate) fn rungs_for_database(
    presets: &[FovPreset],
    min_fov_deg: f32,
    max_fov_deg: f32,
) -> Vec<FovPreset> {
    let in_range = |p: &FovPreset| (min_fov_deg * 0.8..=max_fov_deg * 1.25).contains(&p.fov_deg);
    let mut out: Vec<FovPreset> = Vec::new();
    for p in presets {
        if in_range(p) || ultra_wide_reach(max_fov_deg, p.fov_deg) {
            out.push(*p);
        } else {
            for r in range_rungs_reaching(min_fov_deg, max_fov_deg, p.fov_deg) {
                if !out.iter().any(|q| same_rung(q, &r)) {
                    out.push(r);
                }
            }
        }
    }
    if !presets.iter().any(in_range) {
        for r in db_range_ladder(min_fov_deg, max_fov_deg) {
            if !out.iter().any(|q| same_rung(q, &r)) {
                out.push(r);
            }
        }
    }
    out
}

/// Aspect-aware default FOV ladder (rungs validated on 47 phone frames; shared by the
/// CLI and Flutter). Landscape tries main-camera horizontal spans first, portrait the short side;
/// the last rung is an ultra-wide (0.5×) lens across the same side.
pub fn aspect_ladder(width: u32, height: u32) -> Vec<FovPreset> {
    let landscape = width >= height;
    let mut v = if landscape {
        vec![
            FovPreset {
                fov_deg: 70.0,
                max_error_deg: 9.0,
            },
            FovPreset {
                fov_deg: 55.0,
                max_error_deg: 8.0,
            },
            FovPreset {
                fov_deg: 42.0,
                max_error_deg: 7.0,
            },
        ]
    } else {
        vec![
            FovPreset {
                fov_deg: 46.0,
                max_error_deg: 7.0,
            },
            FovPreset {
                fov_deg: 60.0,
                max_error_deg: 8.0,
            },
            FovPreset {
                fov_deg: 33.0,
                max_error_deg: 6.0,
            },
        ]
    };
    v.extend([
        FovPreset {
            fov_deg: 20.0,
            max_error_deg: 5.0,
        },
        FovPreset {
            fov_deg: 13.0,
            max_error_deg: 3.5,
        },
    ]);
    v.push(if landscape {
        FovPreset {
            fov_deg: 105.0,
            max_error_deg: 10.0,
        }
    } else {
        FovPreset {
            fov_deg: 88.0,
            max_error_deg: 8.0,
        }
    });
    v
}

/// A rung around a FOV read from metadata: ±15%, because headers are hints, never truth.
pub(crate) fn hint_preset(fov_deg: f32) -> FovPreset {
    FovPreset {
        fov_deg,
        max_error_deg: fov_deg * 0.15,
    }
}

/// Hint rung for a 35 mm-equivalent focal length (EXIF FocalLengthIn35mmFilm) on a frame of
/// this size, converted on the camera's native frame (`CameraParams::from_equivalent_focal_35mm`).
/// None for an implausible focal length or a FOV outside (0.2°, 120°).
pub fn focal_35mm_hint(mm: f32, width: u32, height: u32) -> Option<FovPreset> {
    let cam = CameraParams::from_equivalent_focal_35mm(mm as f64, width, height).ok()?;
    let fov = cam.horizontal_fov_deg(width);
    (0.2..=120.0)
        .contains(&fov)
        .then(|| hint_preset(fov as f32))
}

/// Whether `presets` starts with an informed guess: a first rung that is no rung of the
/// built-in ladder for this frame shape came from a header, a focal-length hint or the
/// caller, and the staged search probes it longer (`search::HINTED_PROBE_PATTERNS`).
pub(crate) fn first_rung_informed(presets: &[FovPreset], width: u32, height: u32) -> bool {
    let ladder = aspect_ladder(width, height);
    presets
        .first()
        .is_some_and(|p| !ladder.iter().any(|q| same_rung(p, q)))
}

pub(crate) fn same_rung(a: &FovPreset, b: &FovPreset) -> bool {
    a.fov_deg == b.fov_deg && a.max_error_deg == b.max_error_deg
}

/// Hint rungs first, then `ladder` without the rungs within 1° of a hint. Hints are only
/// hints: when they fail, the rest of the ladder still runs.
pub fn ladder_after_hints(hints: &[FovPreset], ladder: &[FovPreset]) -> Vec<FovPreset> {
    let mut out = hints.to_vec();
    for p in ladder {
        if !out.iter().any(|q| (q.fov_deg - p.fov_deg).abs() < 1.0) {
            out.push(*p);
        }
    }
    out
}

/// `presets` with the caller's 35 mm focal-length hint (`SolveOptions::focal_length_35mm`)
/// in front, when there is one.
pub(crate) fn with_focal_hint(
    base: &SolveOptions,
    width: u32,
    height: u32,
    presets: &[FovPreset],
) -> Vec<FovPreset> {
    match base
        .focal_length_35mm
        .and_then(|mm| focal_35mm_hint(mm, width, height))
    {
        Some(h) => ladder_after_hints(&[h], presets),
        None => presets.to_vec(),
    }
}

/// Header hint rungs (possibly none) placed before the aspect ladder; rungs within 1°
/// are deduplicated. Headers are hints: after they fail, the ladder still runs.
#[cfg(feature = "imageio")]
pub fn presets_with_hints(
    meta: &crate::imageio::ImageMeta,
    width: u32,
    height: u32,
) -> Vec<FovPreset> {
    ladder_after_hints(&meta.solve_hints(), &aspect_ladder(width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One database clamps a ladder to its range. A rung below the range that its sweep
    /// reaches takes those sweep rungs in its place, closest first, so an upright 0.72° frame
    /// starts at the 1–2.5° database's 1° rung; the rest of the range follows, as when nothing
    /// was in range. In-range rungs and ladders that reach nothing behave as before.
    #[test]
    fn database_rungs_put_a_hint_below_the_range_first() {
        let rungs_of = |p: &[FovPreset]| p.iter().map(|r| r.fov_deg).collect::<Vec<_>>();
        let sorted = |mut v: Vec<f32>| {
            v.sort_by(f32::total_cmp);
            v
        };
        let hinted = ladder_after_hints(&[hint_preset(0.718)], &aspect_ladder(1080, 1920));
        let rungs = rungs_of(&rungs_for_database(&hinted, 1.0, 2.5));
        assert_eq!(rungs[..2], [1.0, 1.0546875]);
        assert_eq!(sorted(rungs), sorted(rungs_of(&db_range_ladder(1.0, 2.5))));
        assert!(first_rung_informed(
            &rungs_for_database(&hinted, 1.0, 2.5),
            1080,
            1920
        ));

        let phone = aspect_ladder(4000, 3000);
        assert_eq!(
            rungs_of(&rungs_for_database(&phone, 10.0, 80.0)),
            rungs_of(&phone)
        );
        // An ultra-wide hint above the wide range stays first; narrow ranges drop it
        let ultra = ladder_after_hints(&[hint_preset(106.0)], &phone);
        assert_eq!(rungs_of(&rungs_for_database(&ultra, 10.0, 80.0))[0], 106.0);
        assert!(!rungs_of(&rungs_for_database(&ultra, 5.0, 10.0)).contains(&106.0));
        assert_eq!(
            rungs_of(&rungs_for_database(&phone, 1.0, 2.5)),
            rungs_of(&db_range_ladder(1.0, 2.5))
        );
    }

    /// The built-in ladder is an uninformed guess; a hint in front of it, or a caller's own
    /// FOV, is informed. A hint 0.02° off a ladder rung replaces that rung and still counts.
    #[test]
    fn informed_first_rungs() {
        let (w, h) = (720, 1280);
        let ladder = aspect_ladder(w, h);
        assert!(!first_rung_informed(&ladder, w, h));
        assert!(!first_rung_informed(&ladder[1..], w, h));
        assert!(!first_rung_informed(&[], w, h));
        let hinted = ladder_after_hints(&[hint_preset(45.98)], &ladder);
        assert!(first_rung_informed(&hinted, w, h));
        let own = [FovPreset {
            fov_deg: 70.0,
            max_error_deg: 9.0,
        }];
        assert!(first_rung_informed(&own, w, h));
        // A portrait frame's ladder starts at 46°: 70° ±9° is a rung only of the landscape one
        assert!(!first_rung_informed(&own, h, w));
    }

    /// The probe reaches upstream as a pattern budget (the same search on every machine);
    /// the other passes keep upstream's backstop.
    #[test]
    fn probes_carry_their_pattern_budget() {
        let o = SolveOptions::new(40.0);
        let passes = crate::search::schedule(3, Some(5000), false, false);
        let cfg = |i: usize| pass_config(&o, 800, 600, &passes[i]).unwrap();
        assert_eq!(
            cfg(3).max_patterns_checked,
            Some(crate::search::DEEP_PROBE_PATTERNS)
        );
        assert_eq!(
            cfg(0).max_patterns_checked,
            Some(SolveConfig::DEFAULT_MAX_PATTERNS_CHECKED)
        );
    }

    /// A known FOV's sky-mask fallback is one attempt with every centroid, capped at the hinted
    /// probe's pattern budget (480 000) rather than the whole timeout, which still caps it
    #[test]
    fn the_known_fov_fallback_carries_its_pattern_cap() {
        for t in [Some(1234), None] {
            let pass = crate::search::known_fov_fallback(t);
            assert_eq!(pass.timeout_ms, t);
            let mut o = SolveOptions::new(40.0);
            o.timeout_ms = t;
            let cfg = pass_config(&o, 800, 600, &pass).unwrap();
            assert_eq!(cfg.max_patterns_checked, Some(480_000));
            assert_eq!(
                cfg.max_patterns_checked,
                Some(crate::search::HINTED_PROBE_PATTERNS)
            );
            assert_eq!(cfg.pattern_checking_stars, u32::MAX);
            assert_eq!(cfg.solve_timeout_ms, t);
        }
    }

    /// A single solve's sky-mask fallback is configured with the known-FOV pass
    /// ([`crate::search::known_fov_fallback`]), and its failure's total time covers the sky map
    #[test]
    fn a_single_solve_masks_with_the_known_fov_pass() {
        use crate::skymask::probe;
        let s =
            Solver::from_file(&unisolver_synth::test_db_file("unisolver_core_test.db")).unwrap();
        let mut o = SolveOptions::new(30.0);
        o.timeout_ms = Some(1500);
        probe::BUDGET.set(None);
        probe::MAPPED_MS.set(None);
        let out = s
            .solve(&crate::skymask::tests::textured_frame(), &o)
            .unwrap();
        assert!(!matches!(out.status, SolveStatus::Ok), "{:?}", out.status);
        let want = pass_config(
            &o,
            1024,
            768,
            &crate::search::known_fov_fallback(o.timeout_ms),
        );
        assert_eq!(probe::BUDGET.get(), Some(probe::budget(&want.unwrap())));
        let mapped = probe::MAPPED_MS.get().expect("the sky map was built");
        assert!(
            out.timing.total_ms >= mapped,
            "{} < {mapped}",
            out.timing.total_ms
        );
    }

    /// The narrow-field options are off unless asked for, and pointing hints are checked
    #[test]
    fn narrow_options_default_off_and_pointing_hints_are_checked() {
        let o = SolveOptions::new(2.0);
        assert!(o.pointing_hint.is_none() && !o.narrow_blind);
        assert_eq!(o.narrow_fallback_ms, 2000);
        let ok = PointingHint {
            ra_deg: 83.8,
            dec_deg: -5.4,
            radius_deg: None,
        };
        assert!(ok.validate().is_ok());
        assert!(PointingHint {
            radius_deg: Some(2.0),
            ..ok
        }
        .validate()
        .is_ok());
        for bad in [
            PointingHint {
                dec_deg: 91.0,
                ..ok
            },
            PointingHint {
                ra_deg: f64::NAN,
                ..ok
            },
            PointingHint {
                radius_deg: Some(0.0),
                ..ok
            },
            PointingHint {
                radius_deg: Some(f64::INFINITY),
                ..ok
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }
}
