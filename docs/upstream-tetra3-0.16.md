# tetra3rs v0.14.1 – v0.16.0: sync assessment

Assessed 2027-01-01 against unisolver v0.7.7 (tetra3rs pinned at v0.14.0 + 3 patches).
**Decision: stay on v0.14.0.** Take v0.14.1 with the next data release, together with a corrected
star catalog and a regenerated W tier. Do not take v0.15.0 / v0.16.0 until upstream fixes the
noise estimate on black-clipped frames and the extraction is retuned for phone photos.

| Release | What reaches unisolver | Decision |
|---|---|---|
| v0.14.1 | No Rust change. The test catalog `data/gaia_merged.bin` is corrected (proper motions); a regression test reads it | With the next data release: new catalog + W regenerated |
| v0.15.0 | Centroid extraction replaced by a matched-filter pipeline; `std` becomes a feature; `Centroid::cov` becomes the position covariance | Not now: phone photos regress, stacked frames lose every detection |
| v0.16.0 | WCS refit on the final matches (#90); blind solves keep a calibrated camera's scale (#97); calibration parity errors (#88/#89) | Small gain for us; cannot be taken without v0.15.0 |

## v0.14.1: the star catalog

Our `third_party/tetra3/data/gaia_merged.bin` (vendored 2026-09-27) is the faulty catalog: its
proper-motion fields carry BP/RP magnitudes (Barnard's star reads pm = (9.79, 6.96) mas/yr,
Arcturus 0/0), so every star moves ~0.1″ in a fixed direction by 2026 while the real proper
motions are ignored.

- **Affected tier: W (10–80°, bundled) only.** N1–N3 are built from the seiza catalogs, whose
  positions are already propagated to epoch 2025.5 (proper motion 0), so they are correct.
- **Size of the error on W.** Cross-matched with the seiza G ≤ 11 catalog, W's stars (G ≤ 7.5)
  are off by 0.26″ median, 0.99″ p90, 3.9″ p99, 67″ at most (10% above 1″). W frames are
  85–250″ per pixel, so every star is within a pixel: no measurable effect on solving or accuracy.
  This is a correctness cleanup.
- **Why it has to come with the sync.** CI runs the vendored tetra3 tests, and the new
  `catalog_proper_motion_test` fails on the faulty catalog. Syncing to v0.14.1 or later means
  replacing `gaia_merged.bin` with upstream's corrected file
  (`https://storage.googleapis.com/tetra3rs-testvecs/gaia_merged.bin`, ~17 MB) and regenerating W.

## v0.15.0: the new extraction

The sync itself is mechanical: the rebase onto v0.16.0 has no conflicts, patches 0001–0003 apply,
and the database format (version 2, `PACKED_ENTRY_BYTES`) is unchanged, so no tier needs
re-encoding. The port of unisolver is small:

- add `examples` to the lock's `include` (upstream's Cargo.toml now declares `[[example]]` targets,
  and the workspace does not parse without them);
- read the elongation diagnostic from `Centroid::shape` (`cov` is now the position covariance);
- `local_bg_block_size` → `bg_block_size` in the banded extraction;
- `ExtractionOptions::Fast` runs the new pipeline (upstream removed its separate fast extractor).

What it does to solving, measured with `solvecli` on the maintainers' private corpus, one tier
database per set:

| Extraction | W: 60 phone photos | 24 phone stacks (PNG) | N1: 1 FITS | N2: 3 FITS | N3: 11 FITS |
|---|---|---|---|---|---|
| v0.14.0 (baseline) | 57 | 18 | 1 | 3 | 11 |
| v0.16.0, σ10 / σ5 unchanged | 23 | 4 | 1 | 3 | 11 |
| `psf_sigma` 1.0 | 51 | 6 | 1 | 3 | 11 |
| `psf_sigma` 1.0, hot-pixel rejection off | 53 | 6 | 1 | 3 | 11 |
| `psf_sigma` 1.0, σ7 / σ4 | 56 | 4 | 1 | 3 | 11 |
| `psf_sigma` 1.0, hot-pixel rejection off, σ6 / σ3.5 | 56 | 6 | 1 | 3 | 11 |

- **Clean sensors improve.** On the FITS frames extraction is 2–3× faster (M24: 254 → 115 ms),
  the residuals mostly drop (IMAGE_001: rmse 2.80″ → 1.19″; N3 frames ~1.1″ → ~1.0″), the same
  frames solve and the centres move 0.06–1.4″.
- **Phone photos regress.** Their stars are sharp (measured PSF σ 0.4–0.75 px). With the default
  `psf_sigma` of 1.5 the hot-pixel gate (width under 0.4 · `psf_sigma`) discards most of them:
  a frame with ~115 regions above σ10 keeps 23. Retuned, W comes back to 56 of 60 (one frame
  short of the baseline), median solve 53 → 37 ms, centres within half a pixel of the baseline's.
- **Black-clipped frames get no detections (upstream bug).** The phone stacks have 99.9% of their
  pixels at exactly 0. On clipped frames the new pipeline takes the noise from the pixels above
  the clip, which here are the stars themselves (σ = 0.78 of full scale), and the threshold ends
  above every star. No setting reaches it; a dither of a few thousandths restores ~116 detections.
  To be reported upstream rather than worked around here.
- **Not retuned:** the star-cores fallback's ladder (σ45 … σ1440) is set on the old σ scale, and
  the profiles' σ values would need the whole corpus (smart-telescope previews included), not
  the sets above.

## v0.16.0: the solver fixes

- **#90**, refit on the final matches: the attitude is fitted again after the last clip, a small
  accuracy gain (fractions of a pixel).
- **#97**, calibrated scale in blind solves: applies only when the camera model carries
  distortion. Blind solves with an uncalibrated camera still take the scale of the 4-star match,
  so it does not address scale errors on narrow frames; unisolver's own scale re-measurement
  (`scale.rs`) runs from 20° up only.
- **#95**, brightest centroids first: overlaps with the staged search unisolver already runs.
- **#88**, `Solution.prob`: only its documentation changed (a lower score is stronger evidence,
  no guaranteed false-positive rate); scoring and defaults are unchanged. unisolver documents no
  meaning for `prob`, so nothing changes here.
- **#88 / #89**, multi-image calibration errors on an even parity split and skips failed
  distortion inversions: stricter, no change needed in `calibrate.rs`.

## When to look again

1. Upstream fixes the noise estimate on black-clipped frames.
2. `psf_sigma`, the profiles' σ values and the star-cores ladder are retuned on the whole private
   corpus (phone photos and stacks, smart-telescope previews, FITS), with the solve counts,
   residuals and timings of v0.14.0 as the bar.
3. The sync then follows docs/upstream.md, with the catalog swap and W regeneration of v0.14.1.
