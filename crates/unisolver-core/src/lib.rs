//! unisolver-core: FFI-agnostic facade over tetra3 (spec §5.2 guarantee #1 —
//! this crate must never import FRB or any binding-framework types).
pub mod aberration;
pub mod annotate;
pub mod attribution;
mod bands;
mod barrel;
pub mod calibrate;
pub mod camera;
mod center;
pub mod constellations;
pub mod coords;
mod cores;
pub mod dso;
pub mod ephemeris;
pub mod error;
pub mod frame;
pub mod grid;
#[cfg(feature = "imageio")]
pub mod imageio;
mod lens;
mod names;
pub mod names_pack;
#[cfg(feature = "narrow")]
pub mod narrow;
pub mod outcome;
pub mod pool;
mod quat;
#[cfg(feature = "satellites")]
pub mod satellites;
mod scale;
mod search;
pub mod sky;
mod skymask;
pub mod solver;
mod spread;

pub use aberration::days_since_j2000;
pub use annotate::{
    AnnotateOptions, Annotations, Annotator, DsoAnnotation, DsoOutline, LanguageCode,
    LayerAvailability, NamedStarAnnotation, OutlineContour, SatelliteAnnotation, StarAnnotation,
};
pub use attribution::{data_attributions, DataAttribution};
pub use calibrate::{CalibModel, CalibrationReport, CalibrationSession};
pub use camera::{CameraParams, DistortionParams};
pub use coords::{center_to_topleft, topleft_to_center};
pub use ephemeris::Observer;
pub use error::{CoreError, Result};
pub use frame::{Frame, PixelData};
pub use grid::{GridEdge, GridKind, GridLabel, GridLineAnnotation, GridSystem};
pub use names_pack::NamesPack;
pub use outcome::{CentroidOut, MatchOut, SolveOutcome, SolveStatus, SolvedGeometry, Timing, Wcs};
pub use pool::{PoolAttempt, PoolOutcome, SolverPool, TierInfo, TierKind};
pub use sky::Viewport;
#[cfg(feature = "imageio")]
pub use solver::presets_with_hints;
pub use solver::{aspect_ladder, focal_35mm_hint, ladder_after_hints};
pub use solver::{
    DbProperties, ExtractionOptions, ExtractionProfile, FovAttempt, FovPreset, PointingHint,
    SolveOptions, Solver,
};

#[doc(hidden)]
pub mod test_support {
    pub fn wxyz(q: &numeris::Quaternion<f32>) -> [f32; 4] {
        crate::quat::quat_to_wxyz(q)
    }

    /// Timings and verdict of the sky mask on one frame (tooling hook, not API)
    #[derive(Clone, Copy, Debug)]
    pub struct SkyMaskStats {
        /// One extraction of the frame with the given profile
        pub extract_ms: f32,
        pub build_ms: f32,
        pub fill_ms: f32,
        /// Share of the blocks with a finite background that are sky, as the gate takes it
        pub sky_fraction: f32,
        pub applies: bool,
    }

    /// Times extraction, mask build and fill; fills whether or not the mask applies. The
    /// extraction runs once untimed first, so its time is a warm one like the other two; build
    /// and fill run in the same thread pool as the extraction, as the solvers run them.
    pub fn sky_mask_stats(
        frame: &crate::Frame,
        profile: crate::ExtractionProfile,
    ) -> crate::Result<SkyMaskStats> {
        let pool = crate::solver::build_pool()?;
        let ms = |t: std::time::Instant| t.elapsed().as_secs_f32() * 1000.0;
        crate::solver::extract_frame(frame, &profile.resolve(), &pool)?;
        let t = std::time::Instant::now();
        crate::solver::extract_frame(frame, &profile.resolve(), &pool)?;
        let extract_ms = ms(t);
        let t = std::time::Instant::now();
        let mask = pool.install(|| crate::skymask::build(frame))?;
        let build_ms = ms(t);
        let t = std::time::Instant::now();
        pool.install(|| crate::skymask::fill(frame, &mask))?;
        let fill_ms = ms(t);
        Ok(SkyMaskStats {
            extract_ms,
            build_ms,
            fill_ms,
            sky_fraction: mask.sky_fraction(),
            applies: mask.applies(),
        })
    }

    /// The sky-masked copy of a frame, ignoring the applicability gate
    pub fn sky_masked_frame(frame: &crate::Frame) -> crate::Result<crate::Frame> {
        crate::skymask::fill(frame, &crate::skymask::build(frame)?)
    }
}
