# Changelog

## Unreleased

## 2027-01-01 — v0.7.8

1. **A narrow frame given a pointing that misses it is refused, not solved somewhere else.**
   The narrow-field engine's hinted search ranks thousands of triangle poses in every FOV-sized
   window of its circle, of both parities and across the FOV tolerance, and keeps the best.
   When the field lies outside the circle that best is a chance alignment of 8–11 stars, and
   the engine's own check, which accepted a chance probability of 1e-5 as for a single pose,
   let it through. Thanks to Fluorine Zhu, who found it on the central 0.18° of a DSS2 survey
   frame at RA 305°, Dec +40°: pointed at Dec +41°, it solved 1.04° off, mirrored, with 10
   matches at 2.8e-9. A hinted solution now needs a chance probability of 1e-12 or less (a
   blind one still 1e-5 with its twelve matches); anything else goes to the blind search as
   before, which solves the frame right or refuses it. That frame now returns NoMatch, and a
   regression test keeps it and an eight-star field from the same survey (`testdata/narrow`).
   It was not that frame alone. Twelve such 0.18° frames, pointed 0.5°, 1° and 2° off in eight
   directions with a radius of 0.18° and 0.5° (576 solves), came out elsewhere 34 times (prob
   5e-11 to 2e-6, 8–11 matches); now none does, and 128 solve right instead of 124. Pointed a
   quarter of the field off, all twelve still solve with the same matches, the two sparsest
   with eight at 1e-15 and 3e-15. On the package's simulated frames, hinted solves at 0.18–0.6°
   are unchanged (191 of 200 at 0.18°, all at 0.25–0.6°, true solutions at 7e-31 or less,
   medians 24–60 ms as before), and so are blind solves at 0.4–3.1°. A frame pointed 1° off
   solved as often as before (0.18°: 98 of 200, against 96) and never wrong, before or after.
   The cost falls on frames whose pointing misses: where the hinted search used to return a
   wrong field it now leaves the time to the blind search, so the reported frame fails in 1.4 s
   where it was solved wrong in 0.4 s.

2. **Narrow blind solves take milliseconds, with upstream seiza's later solver work.** The
   narrow-field engine's matcher (`unisolver-starmatch`, derived from seiza 0.19.2) gains seven
   changes from seiza 0.32–0.40, one commit each: every solution carries the chance that a wrong
   field matches as well across the whole search (#275); a blind batch stops at its first verified
   field (#317); accepted solutions are refitted against every catalog star in the frame (#321);
   blind fields are verified from their quad's own solution before any triangle search (#323); a
   field that stands out ends the search early (#326); matching finds nearest detections by binary
   search (#327); and the hinted search runs its windows and counts its candidates' inliers in
   parallel, keeping their order so the same candidate wins (#318). Two departures: the search-wide
   probability scores a real eight-match field at 1e-3 to 5e-3, past seiza's hinted limit of 1e-3,
   so that limit is now a `SolveHint` field the engine sets to 1.0 and the engine's own check
   (1e-12, entry 1) still decides; and a field verified from its quad is kept only when the refit's
   residual is under a pixel, since on 3000 px frames the quad's fit drifted past the match radius
   at the edges and settled on 13–15 of 42 stars, which the engine then refused. On the package's
   simulated frames (`ops verify NP --set synth`), blind medians at 0.25–3.1° fall from 78–120 ms to
   1–18 ms on clean and realistic frames, and at 0.4–3.1° from 75–129 ms to 67–82 ms on hard ones;
   2,347 of 2,700 blind frames solve against 2,335, never wrong. Hinted solves succeed as before
   (191 of 200 at 0.18°, all at 0.25–0.6°) with medians of 18–43 ms against 26–54 ms. Timeouts still
   stop within about 50 ms of the deadline. The file formats and the index bytes are unchanged, so
   installed packages keep working. The two DSS2 frames of entry 1 solve with the same matches; the
   denser one's residual falls from 1.55″ to 1.48″.

## 2026-12-26 — v0.7.7

1. **The star-cores fallback tries its steps on several threads.** Each threshold's attempts (up
   to twelve narrow steps) ran one after another and were most of what the fallback added to a
   frame that fails. They now share the engine's thread pool (up to four threads), and the first
   step in order that solves wins, whichever finishes first. On the 99 local frames that reach
   the fallback, outcomes, attempts and solutions are those of v0.7.6. Six frames measured
   again: a phone photo, a stack and a preview of 1–12 Mpx that fail pay 0.2–0.4 s instead of
   0.7–1.1 s, and 24 Mpx phone photos 0.6 s instead of 1.2 s, now mostly their six extractions.

## 2026-12-25 — v0.7.6

1. **Stacked, stretched deep-sky frames solve from their stars' cores.** A smart telescope's
   previews and processed JPEGs carry light the extraction thresholds (σ10, σ5) were not set
   for. Nebulosity passes them as blobs that swallow the stars lying on them and outweigh the
   rest, and a bright star's halo swells its blob until it takes in its neighbours and moves
   its centroid by pixels, so the brightest detections are not stars or sit off them. When
   every other step has failed on a blind solve of a field below 10°, the frame is now
   extracted again at rising thresholds (σ45, doubling up to σ1440, until a list solves or
   fewer than five detections are left), and each list gets one short attempt (patterns from
   its 20 brightest, at twice the databases' pattern tolerance) on the FOV, on each ladder
   rung below 10° or, in a pool, on each narrow step of the plan. On 112 frames from a smart
   telescope's gallery (stacked previews about 2° wide, 2–29 Mpx), 61 → 91 solve; 17 of the
   rest hold no field to solve (the Sun, the Moon, landscapes, a stitched panorama, star
   trails) and four are deep-sky frames (two of M42, one of IC 410, a mosaic). On 36 processed
   previews of about 1.5 Mpx, crops of 0.7–3.9°, 3 → 31 solve; the rest are the Moon and four
   crops.
   Each of the 58 new solves lies within 0.5° of the target its frame is labelled with, and
   each of the 64 frames that solved before solves at the same position through the same
   attempts, in the same time. A frame the fallback solves has first failed every other step
   (about 5 s on a desktop with four tiers and no FOV hint) and then takes a median of 0.1 s
   more, at most 0.8 s. Frames that still fail pay a median of 33 ms (1%) more on the first
   set, where those without stars stop after a threshold or two, and at most 0.8 s (15%); the
   five of the second set, which run most of the thresholds on all twelve narrow steps, pay
   0.5–1.4 s (10–27%). The fallback follows `SolveOptions::retry_alternate_profile` (default
   on) and never runs for tracking or a custom extraction; a solve from it reports
   `extraction_retried`, and a pool's `extract_count` counts its extractions (up to six). No
   option or field is new: the C library, the Flutter plugin and solvecli take it as they
   are.
2. **`strict_fov`: a pool tries the caller's FOV and nothing else.** A new option, off by
   default, for callers who know the frame's FOV (a telescope's optics, a fixed lens). With
   it a pool's automatic solve takes `fov_estimate_deg` within `fov_max_error_deg` (12% of
   it, at least 0.3°, when unset) as its whole plan: that one rung on the tiers its
   tolerance reaches, searched in stages. Header hints, the aspect ladder and the other
   tiers' sweeps are left out, so the solve ends, or reaches a fallback, after those tiers
   alone. On the 148 frames of entry 1, with four tiers and the FOV given 5% off, all 122
   that solve without the option solve with it, at centres within 2.5″: the 58 the
   star-cores fallback solves in 0.17 s instead of 4.3 s (medians; at most 0.5 s), the 64
   the regular search solves in 73 ms instead of 2.3 s. A wide tolerance states a range:
   2.75 with 2.25 (0.5–5°) solves the 121 frames inside it, the fallback's in 0.28 s (at
   most 0.9 s). A frame that does not have the stated FOV fails, in about 0.4 s: solve again
   without the option when the frame may be anything. With the narrow-field package
   registered, the engine's fallback step still comes before the star cores and takes its
   `narrow_fallback_ms` (2 s) on a stacked frame it cannot solve (2.2 s in all on the
   previews; 0.19 s with it set to 0).
   Without the option nothing changes: a pool uses neither field (Rust, Dart), and the C
   library's `fov_deg` and `solvecli --pool --fov` go first while every tier they have not
   reached still sweeps its range. Six previews solved both ways with the build before and
   after make the same attempts and reach the same centres. Dart:
   `SolveOptionsDto.strictFov`, an optional constructor argument, so calls written before it
   compile as they are. C: `"strict_fov": true` next to `fov_deg`; without `fov_deg` or
   `camera` it is an error. solvecli: `--strict-fov`, `--fov-error`, `--narrow-fallback-ms`.
   The C documentation said a pool given `fov_deg` tries only the tiers covering it; it
   never did, and now says what happens.

## 2026-12-20 — v0.7.5

1. **Wide frames with a lit foreground solve from the sky that is left.** Trees, buildings or
   walls lit by streetlights can outshine the stars and fill most of a frame with texture, so
   too few of the detections come from the sky. When every other step has failed on a blind
   solve of a field 10° or wider (the full-frame ladder, the alternate extraction profile, the
   centre fallback and, in a pool, the narrow-field engine), the frame is cut into 16 px blocks.
   Blocks whose background is rough against the image's own noise (about one grey level on
   8-bit images) are treated as lit foreground and filled with the surrounding sky background
   plus matching noise, and the frame is solved again with a short search: the first rung and
   the next two, or, for a known FOV, one attempt capped at 480 000 patterns. On the 60 phone
   frames of the regression set, 56 → 57 solve (the new one has a lit foreground over about
   three quarters of the frame); on 22 new phone photos, 14 → 14; on the occluded frames of a
   39° wide camera, 26 → 29 of 38. 16 frames with no stars (walls, empty frames) solve neither
   before nor after. Every frame that solved before still solves at the same position (within
   0.01°) and in the same time (median +0.1%). Failing frames that do not take the fallback pay
   a median of 3 ms more; those that take it and still fail pay a median of 49% (at most 65%)
   of their failure time more on the ladder path (failures of 1 s or more), and 40% (at most
   41%) more in a pool given a FOV hint, which still runs a ladder (failures of 200 ms or
   more). With the FOV known (a single database given the FOV), the wide camera's frames go
   27 → 29 of 38, the regression set's new solve also solves given its 43°, and the failures of
   200 ms or more that take the fallback pay a median of 46% (at most 75%) more (the two
   shorter ones 15 and 99 ms more). The mask itself costs 1–15 ms: 1.4 ms on
   a 2 Mpx frame, about 5 ms on 9–12 Mpx phone frames.
   On a 4-core aarch64 board the wide camera's frames give the same solves; failing frames that
   take the fallback pay a median of 46% (at most 55%) more on the ladder path and 77% (at most
   114%) more with the FOV known, where the slower search first hits the timeout (about 4 s) and
   the masked attempt then needs about 3 s more. On a phone (8 cores) the ladder path pays a
   median of 39% (at most 73%) more, and frames that solved before take the same time.
   `SolveOptions::sky_mask` (default on) turns it off and `SolveOutcome::sky_masked` marks a
   solve that came from it (a pool's `extract_count` counts the masked frame's extraction);
   solvecli has `--no-sky-mask` and adds ` sky-masked` to such solves. The C library and the
   Flutter plugin keep the default and expose no new field.

## 2026-11-25 — v0.7.4

1. **Wide meteor and security cameras solve, with a lens fitted over the whole frame.** A
   1920×1080 meteor camera spans 86° across where a pinhole of its centre gives 68°: its barrel
   puts Betelgeuse 55 px inside where that pinhole puts it, 640 px from the centre. The pinhole
   pattern match found no pattern on 42 of 44 of its frames, and the 2 it solved matched faint
   detections by chance (1030″ rms) while the edges lay up to 150 px off. When the full-frame
   ladder fails now, its rungs of 50° or wider solve the frame's centre (28° across at each
   rung's scale) from the same detections. That solve is carried over the frame by tracking
   under a match radius tightened to 4 px, and a lens (focal length, k1, k2) is grown outward
   from the centre 100 px at a time, pairing catalog stars with detections within 6 px. A wide
   solve of the whole frame whose stars scatter by more than 3 px without a fitted lens is
   carried over the same way. On the 44 frames: 2 → 43 solved, 0 → 43 with a lens, median rms
   1063″ → 152″ (about a pixel). On five frames checked, 570–750 catalog stars fall within 3 px
   of an independent detection, out to 900 px from the centre (about 100, all near the centre,
   before the lens was grown), and their lenses agree within 0.1% in focal length, 2% in k1 and
   5% in k2. The phone, stacked and FITS/XISF regression sets solve as before (44/47, 12/13,
   19/25, 6/6) in the same places, except one phone photo that had matched by chance at 957″
   and now fits a lens at 99″ (0.09° away). A wide frame that still does not solve fails about
   0.6 s later. `SolveOptions::solve_centre` (default on) and solvecli's `--no-centre` turn the
   centre's solve off.

## 2026-11-05 — v0.7.3

1. **solvecli calibrates from FITS frames.** `--calibrate-out` read its frames with the raster
   decoder, so a FITS frame stopped it with "Unsupported … fits". It now reads them like the
   solving path does: FITS, XISF, PNG, JPEG and TIFF.
2. **Ultra-wide phone photos solve.** A 0.5× lens of 13 mm equivalent spans 106° across a
   landscape 4:3 frame. That is above the wide tier's 100° tolerance, so the EXIF hint was
   dropped and the photo failed, although the 10–80° tier solves it from that hint (a 103°
   frame from hints at 100° and 110°). A hint from 100° to 120° now goes to the widest tier
   when it is within 1.5× of that tier's maximum, in a pool and on a single database. The phone
   ladder also ends with an ultra-wide rung (105° landscape, 88° upright), so such photos solve
   without EXIF: landscape and upright versions of a 0.5× photo now solve in 74–216 ms with
   EXIF and 1.3–1.4 s without. The 59 phone photos solve as before (55/59) in the same times.
   A photo that does not solve fails about 0.5 s later, after the extra rung.

## 2026-10-08 — v0.7.2

1. **A FOV hint narrower than every tier goes first to the sweep rungs that reach it.** An
   upright 1080×1920 frame from a 250 mm telescope with 2.9 µm pixels is 0.72° across, below
   the 1–2.5° tier's 0.8°. Its header hint was dropped, so the frame ran the wide tier's phone
   ladder and the other tiers' sweeps before the 1–2.5° tier's 1° ± 0.5° rung solved it: 1.6 s
   on an A16 iPhone and 3.5 s on a Snapdragon 865 phone. Such a hint now takes, in its place,
   the rungs of a tier's own sweep that reach it, closest first. The tier still sweeps the rest
   of its range later, so the same attempts run in a new order. Those frames now solve in 5 ms
   and 19–49 ms on the same phones, and in about 6 ms on desktop. The same frames solve as
   before: 34 simulated telescope frames, 20 more as RGB stacks and Bayer subframes, 60 synthetic
   upright 0.72° fields, and the 47 phone photos (44/47). A single database clamps its rungs the
   same way. A frame that does not solve fails up to 0.4 s later on phones, because the first
   rung's deep probe now counts as informed.
2. **Integration guide: mobile apps solving telescope frames.** A new part of section 4 covers
   frames from smart telescopes. They span 0.7–3° and need the 1–2.5° tier. The manifest keeps
   that tier `mobile: false` for phone cameras, so install it with `allowNonMobile: true`. With
   it, simulated 0.72° × 1.28° frames solve 75–98% of the time and 1.2° × 2.1° frames 97–100%;
   without it, almost none solve. The tier fits in a phone's memory: peaks measured 426 MB on an
   A16 iPhone and 608 MB of anonymous memory on a Snapdragon 865 phone. The memory-mapped
   pattern tables are clean pages that iOS does not count.

## 2026-10-07 — v0.7.1

1. **Apps' debug builds solve at full speed.** Cargokit builds the plugin's Rust library with
   `--release` only for profile and release builds, so an app's debug run solved with an
   unoptimized engine, 9–13× slower: 18 photos and FITS frames took 83 s against 6.6 s. The
   workspace now optimizes the engine and its dependencies in debug builds too, keeping debug
   assertions and overflow checks, and the same frames take as long as in a release build. The
   first debug build after updating compiles about as long as a release build.

## 2026-10-07 — v0.7.0

1. **Wide frames with a lit foreground solve.** A solve took the brightest 100 centroids, and
   on a wide frame a foreground lit by streetlights or windows (leaves, branches, buildings, a
   telescope) can outshine every star of a light-polluted sky and take all of them. Blind solves
   of fields 10° or wider now take the centroids cell by cell over the frame (square cells, 8
   along the long side), each cell's brightest in turn, so the open sky keeps its share. On 12
   phone photos the solved count went from 7 to 11; the 47 phone frames of the regression, 24
   stacked frames and 6 FITS/XISF frames solve as before, within 0.07° of where they did. A
   foreground that surrounds a narrow strip of sky still leaves too few stars. Narrower fields,
   tracking and the narrow-field engine keep the brightest. `SolveOptions::spread_wide`
   (default on) and solvecli's `--no-spread` turn it off; the outcome's `centroids` are the list
   the solve took.
2. **EXIF focal lengths on 16:9 and square photos.** The 35 mm-equivalent focal length is now
   read on the camera's native frame, 4:3 (3:2 for 3:2 photos), as phones write it: a 16:9
   photo keeps that frame's long side and a square one its short side. A phone's 16:9 photos
   used to get a hint 6–10% too wide (24 mm: 76.3° instead of the 71.6° they solve at, 47.7°
   instead of 44.2° held upright); on 8 such photos the hints now land within 1.5% of the
   solved field, and 4:3 and 3:2 photos are unchanged. `CameraParams::from_equivalent_focal_35mm` changes
   accordingly. A photo cropped after capture still carries the camera's focal length, so its
   hint misses and the ladder finds the field.

## 2026-10-06 — v0.6.0

1. **solvecli solves with a pool of only the narrow-field package.** It used to stop at the first
   frame with "the pool has no tetra3 tier to annotate with". Annotation needs a tetra3 tier's
   catalog, so such a pool now solves without annotating: it says so once at start and in each
   solution's `layer_notes`, and `--annotate-dir` draws only the centroids and matched stars.
2. **Star databases from the data repository.** The narrower tiers and the narrow-field package
   are now published as release assets of `UMa-Technology/unisolver-data`; point `DbManager` at
   `https://github.com/UMa-Technology/unisolver-data/releases/download/v3/`. Asset names carry
   the file's digest (`unisolver_5_10-cbe3d569.db.zst`) and manifests gain a `revision`. The
   example app uses this address by default.
3. **Downloads follow the system proxy on desktop.** Dart's `HttpClient` reads only the
   `https_proxy` environment variable, which apps started from the Dock or the Start menu do not
   have, so a proxy set in the system settings was ignored and GitHub downloads crawled or
   failed where a proxy is needed (measured: 38 KB/s direct, 2 MB in 4 s through the proxy).
   `DbManager` now takes the environment's proxy and otherwise the system's (a manual HTTP or
   HTTPS proxy on macOS and Windows; `systemProxy()` returns it). PAC scripts are not read.
4. **`DbManager.importFile` installs files downloaded another way.** A tier, package file or
   asset is recognised by size and sha256 against the manifest, whatever its name, then
   decompressed, checked and registered as a download would be; a package registers when its
   second file arrives. The example app's database page has an "Import file…" button.
5. **Manifests and tiers bundled with the app.** `DbManager.seedManifest` caches a manifest the
   app ships unless the cache holds a newer `revision`, and `UnisolverAssets.importBundled`
   installs a tier archive from the app's own assets, so an app can carry, say, the 5–10° tier
   and work offline from the first launch.

## 2026-10-05 — v0.5.0

1. **Databases in tetra3's format 2 (breaking).** The engine moves to tetra3 0.14 and its
   database format 2, whose pattern table keeps only the occupied slots: installed databases
   take about half the space (the bundled 10–80° tier 61 → 29 MB; 5–10° 80 → 41 MB, 2.5–5°
   322 → 165 MB, 1–2.5° 715 → 400 MB) and downloads shrink by 6–12%. Files are still
   memory-mapped, and star extraction is about 15% faster with identical output. Databases
   from earlier releases (the `UNISOLV2` container) no longer load — the error says to download
   them again: `UnisolverAssets.ensureInstalled` replaces the bundled tier, and `DbManager`
   counts an old file as not installed, so `install` fetches the tier again. `DbManager` reads
   `manifest-v3.json` (manifest version 3); hosts keep `manifest.json` (version 2) for earlier
   releases.
2. **A narrow-field engine for desktop pools.** Desktop builds (macOS, Windows, Linux) of the
   C library and the Flutter plugin can register a narrow-field package (a blind pattern index
   and its star tiles) next to the tetra3 tiers: `SolverPool::register_narrow`,
   `unisolver_pool_register_narrow`, `UniSolverPool.registerNarrow`, and directory opens find
   it by its file headers. It takes frames whose known FOV is at most about 3°: first when no
   tetra3 tier covers that FOV, otherwise after they all failed, for `narrow_fallback_ms` at
   most (default 2 s). Frames of unknown FOV reach it only with `narrow_blind`, so phone frames
   and frames without stars fail as fast as before. Tiers and pool attempts report a `kind`
   (`tetra3` or `narrow`); a narrow-field solve annotates with the narrowest tetra3 tier. iOS
   and Android builds are unchanged.
3. **Pointing hints.** `pointing_hint` (`ra_deg`, `dec_deg`, optional `radius_deg`) gives the
   narrow-field engine the approximate pointing of a mount; without a radius it searches one FOV
   around it, for at most half its time, and solves blind when that fails. FITS and XISF file
   entries read one from the header when the caller gives none (`RA`/`DEC`, `OBJCTRA`/`OBJCTDEC`,
   a celestial `CRVAL1`/`CRVAL2`, XISF `Observation:Center:RA`/`Dec`). The tetra3 tiers do not
   use it. solvecli takes `--hint-ra`, `--hint-dec`, `--hint-radius` and `--narrow-blind`.
   Below about 0.4° give one: a blind solve there needs more faint stars than fields away from
   the Milky Way usually hold (integration guide §5).
4. **Narrow-field packages through `DbManager`.** Manifests list multi-file downloads under
   `packages`. `DbManager.installPackage` installs the desktop narrow-field package (its blind
   index and star tiles) after checking free space: file by file, each download resumable and
   verified, a file already in place kept. It then hands both paths to the new
   `registerPackage` callback (for `UniSolverPool.registerNarrow`). `isPackageInstalled` checks
   sizes and file headers, and `removePackage` deletes the files. On iOS and Android it
   refuses, since mobile builds have no narrow-field engine. The example app's database page
   installs it.
5. **Decompressed files are verified.** When the manifest gives `raw_sha256`, `DbManager`
   checks it while decompressing tiers and package files. A mismatch throws
   `DbChecksumException`, installs nothing and removes the archive, so the next install
   downloads again.
6. **`min_engine` is enforced.** `DbManager` refuses a tier or package whose `min_engine` is
   newer than the engine and asks to upgrade, instead of installing a file the engine cannot
   read. `engineVersion()` reports the engine's version.
7. **The narrow-field package is read ahead.** Registering it starts a background read of both
   files, so the first narrow-field frames after a start do not wait on a cold disk.
   `UNISOLVER_NO_PREFETCH=1` turns it off.
8. **Directory opens skip temporary files.** `openDir` (C: `unisolver_pool_open`) no longer
   opens files ending in `.tmp` or `.part`, which interrupted downloads and decompressions
   leave behind, so such a leftover cannot be paired into a narrow-field package.

## 2026-10-04 — v0.4.4

1. **The plugin accepts Dart 3.12.2 and Flutter 3.44.4 or later.** It used to require Dart 3.13,
   so apps on an earlier Flutter release could not add it.
2. **XISF files written by INDIGO open.** INDIGO 2.0 fills the reserved field of the XISF
   preamble with spaces instead of zeros, and the reader rejected every such file ("XISF
   reserved preamble field is not zero"); the field is no longer checked. Its colour frames
   use `pixelStorage="Normal"` (channels interleaved per pixel), which the reader now
   accepts alongside `Planar`.

## 2026-09-29 — v0.4.3

1. **Both constellation illustration sets are credited to their artist.** The painted set
   was credited to UMa Technology by mistake; `dataAttributions()` and the two NOTICE files
   in `lib/optional/` now name the artist for both sets, and the painted set's entry is
   called just "Constellation illustrations".
2. **Outlines for two nebulae OpenNGC lacks.** The Spaghetti Nebula (Sh 2-240, Simeis 147)
   and the bowl of the Pipe Nebula (B 78) now have records of their own with three-level
   outlines, traced from sky-survey images: B 78 from the red Digitized Sky Survey, Sh 2-240
   from the continuum-corrected Virginia Tech Spectral-Line Survey (CC BY-SA 4.0, credited as
   `own_outlines` in `dataAttributions()`). The DSO catalog grows from 771 KB to 796 KB.

## 2026-09-29 — v0.4.2

1. **Solves no longer depend on how fast the CPU is.** The staged search's all-centroid
   probe of the likeliest rung ran for 100 ms (400 ms for a hinted rung). A phone three to
   five times slower than a desktop searched a third as far in that time, so a borderline
   photo the desktop solved at 85 000 patterns failed on the phone. The probe now checks a
   fixed 120 000 patterns (480 000 for a hinted rung), what 100 ms covered on an M2 Max: every
   machine searches the same patterns and gets the same result. On a Snapdragon 865 phone the
   47 test photos now solve as on the desktop (44), and a frame without stars fails about
   0.3 s later. The timeout still caps every pass; `thorough` stays off by default.
2. **Constellation illustrations are no longer bundled.** The painted set shipped with every
   app (3.2 MiB); it is now an opt-in pack like the low-poly one. **Apps that draw the art
   layer must declare** `packages/unisolver_flutter/optional/unisolver_art_western_new.bin` in
   their assets (`ConstellationArtSet.westernNew.load()` returns null otherwise), or read a copy
   they already carry with the new `ConstellationArtFiles(directory)`: a Stellarium sky culture
   directory (`index.json` and its images) or images named by IAU abbreviation. Both implement
   `ConstellationArtSource`.

## 2026-09-29 — v0.4.1

1. **FOV hints no longer lose borderline frames.** The staged search gives the likeliest
   rung one all-centroid probe of 100 ms. A borderline phone frame needed 65–120 ms there
   depending on the FOV estimate, so the EXIF focal length, 0.02° off the ladder's rung, tipped
   it out: the same photo solved without EXIF and failed with it. When the first rung is a hint
   (EXIF, FITS `FOCALLEN` + `XPIXSZ`, `focalLength35mm`) or the caller's own FOV, that probe
   now gets 400 ms; all 44 phone photos that solve plainly solve with EXIF too. A frame without
   stars that carries a hint fails in about 2.3 s instead of 2.0 s.
2. **Prebuilt C libraries for iOS and Android.** Releases now carry
   `unisolver-cabi-vX.Y.Z-ios.zip` (`unisolver.xcframework`: the static library for devices and
   simulators, iOS 12 or later, with a module map so Swift can `import unisolver`) and
   `unisolver-cabi-vX.Y.Z-android.zip` (`libunisolver_cabi.so` for arm64-v8a and x86_64, API 21 or
   later, 16 KB page aligned), for native apps that do not use the Flutter plugin.

## 2026-09-28 — v0.4.0

1. **Constellation art.** Annotation can lay mythology illustrations over the constellation
   figures (`constellationArt`; C `constellation_art`; Rust `AnnotateOptions::constellation_art`):
   each illustration comes back as a mesh of pixel positions to texture-map, placed from three
   anchor stars as Stellarium does, so it follows the lens model and the zoom. Two sets ship
   with the plugin, named by IAU abbreviation: `western_new` (painted, CC BY-SA 4.0, bundled)
   and `western` (low-poly, Free Art License 1.3, one optional file an app declares);
   `ConstellationArtSet.load()` returns their images and `dataAttributions()` their credits.
   The constellation pack moves to format v3 (it carries the anchors). The example draws the
   art behind an "Art" toggle.
2. **Wide frames fit their lens.** A wide solve (20° or more, 30 or more matched stars, no
   camera given) now fits the focal length and a radial distortion term to the frame's own
   stars, with a second term when it predicts left-out stars better and pins the corners
   down, and keeps them when they fit at least 5% better (`solution.lensFitted`; the
   distortion comes back in `wcs.camera`), so annotations follow the lens. On 38 phone photos,
   after the scale refinement below, it was kept for 32 (26 with the second term) and lowered
   the mean residual from 2.1 to 1.2 px without making any worse, at about 5 ms per solve.
   Turn it off with `fitLens: false` (C `fit_lens`, Rust `SolveOptions::fit_lens`);
   calibration sessions keep solving pinhole.
3. **Wide solves re-measure their scale.** A solve without a known camera kept the pixel
   scale its 4-star pattern measured, 1–3% off on wide frames: 73° frames of one phone solved
   anywhere between 72.7° and 75.6°, with the stars at the edges 5–7 px off. Such a solve of a
   wide field (20° or more) now finds the scale at which its brightest stars land on catalog
   stars, re-solves there and keeps the result when they land at least 10% closer
   (`solution.scaleRefined`); narrower fields keep theirs. The same
   frames' scale now comes out between 73.3° and 73.4°, and on 38 phone photos the mean
   residual fell from 2.7 to 2.1 px (1.2 px with the lens fit) without making any worse;
   together with the lens fit it adds 10–20 ms to a wide solve. Turn it off with
   `refineScale: false` (C `refine_scale`, Rust `SolveOptions::refine_scale`); solves given a
   camera or an attitude hint keep theirs.

## 2026-09-28 — v0.3.0

1. **Photos bring their own FOV, time and place.** JPEG, PNG and TIFF files now have their
   EXIF read: the 35 mm-equivalent focal length (or focal length with focal plane
   resolution) becomes the first ladder rung, and the capture time is read when EXIF gives its
   zone. FITS/XISF files contribute `DATE-AVG`, or `DATE-OBS` plus
   half the exposure. Outcomes report `observationUnixMs` and, for photos with GPS,
   `observer` (Rust `SolveOutcome`, Flutter `SolveOutcomeDto`, C JSON), so the solar-system
   layer needs no input from the app; the example now draws it.
2. **Decoded photos can pass their EXIF.** `SolveOptionsDto.focalLength35Mm` (Rust
   `SolveOptions::focal_length_35mm`, C `focal_length_35mm`) puts that focal length's FOV
   first in any ladder, for formats the engine does not decode.
3. **HEIC is rejected with directions.** A HEIC/HEIF file now fails with an error that says to
   decode it on the platform and use a frame entry; the integration guide shows how.
4. **Large frames take less than half the memory.** Frames above 16 Mpx are extracted in
   horizontal bands converted straight from the frame's pixels, without a full-frame f32 copy:
   solving a 26 Mpx astro frame peaks at 290 MB instead of 630 MB (with a narrow tier loaded)
   and gives the same solutions. Smaller frames are extracted as before.
5. **Constellations.** A new constellation pack, `unisolver_constellations.bin` (bundled,
   CC BY-SA 4.0), carries the 88 IAU constellations' figures from the IAU charts and their
   official boundaries. Annotation draws them on request (`includeConstellations`,
   `constellationBoundaries`; C `include_constellations`, `constellation_boundaries`) as
   pixel polylines with names and label positions; load the pack with
   `annotator(constellationsPath: ...)` and `UnisolverAssets.installConstellations()`
   (C `unisolver_annotator_load_constellations`, Rust `Annotator::with_constellations`). The
   names pack now names the constellations in its 13 languages, and `dataAttributions()`
   lists the new source. `annotator()` gains the optional `constellationsPath` parameter.
   `UniAnnotator.constellationAt()` (C `unisolver_annotator_constellation_at_json`, Rust
   `Annotator::constellation_at`) names the constellation a position is in, such as the frame
   centre or a tapped point; the example shows the centre's.
6. **Coordinate grids, and annotation that follows the zoom.** Annotation can draw an
   equatorial grid (J2000) and a horizontal grid (apparent altitude and azimuth with the
   horizon, refraction included) as pixel polylines with chart-style labels anchored on the
   visible edges (`equatorialGrid`, `horizontalGrid`, `gridSpacingPx`; C `equatorial_grid`,
   `horizontal_grid`, `grid_spacing_px`). A new `viewport` option tells the engine what the app
   shows (visible region and zoom), so grid spacing, curve sampling, simplification and label
   positions follow it. `wcsSkyToPixels` / `wcsPixelsToSky` (C `unisolver_wcs_sky_to_pixels` /
   `unisolver_wcs_pixels_to_sky`, Rust `Wcs::sky_to_pixels` / `pixels_to_sky`) convert batches
   through the solve's lens model. The example now draws its overlay in screen space over a
   pinch-zoomable photo, keeps the detection rings behind a toggle and no longer rings a named
   star twice. Its labels are placed by priority so they never overlap; more appear as you
   zoom in.
7. **Previews for FITS and XISF.** `imagePreview(path:, maxSide:)` (Rust
   `imageio::preview` / `load_preview`) turns any supported image into an auto-stretched 8-bit
   preview no larger than `maxSide`, so apps can show astronomical frames that are otherwise
   black. `solvecli --annotate-dir` uses it for FITS/XISF backgrounds.
8. **Annotations stay on the stars when the time is known (behaviour change).** An
   observation time (`observationUnixMs`, and since item 1 the file's header) no longer feeds
   the stellar aberration correction. The solution and its WCS stay in the J2000 catalog
   frame, as other plate solvers report them. With the correction, every annotation layer,
   the grids and the batch transforms landed up to 20″ off the stars (invisible on phone
   photos, 10 px at 2″/px), and the reported centre was as far off the catalog frame, which
   mount sync expects. The time is still reported for the solar-system layer. An explicit
   `observer_velocity_km_s` (Rust `SolveOptions`, C) still asks for the physical pointing.

## 2026-09-28 — v0.2.0

1. **Data attributions from the engine.** `dataAttributions()` (Flutter),
   `unisolver_attributions_json()` (C) and `unisolver_core::data_attributions()` (Rust) return
   the attribution each data source requires (Gaia DR3, Hipparcos, IAU WGSN, OpenNGC,
   Stellarium), so apps no longer hard-code them. The example app shows them under
   "Data sources". The Flutter package now also exports `satellitePositions`.
2. **The names pack is opt-in (breaking).** `unisolver_names.bin` is GPL-2.0-or-later, so the
   plugin no longer bundles it into every app. Declare
   `packages/unisolver_flutter/optional/unisolver_names.bin` in your app's assets and call
   `UnisolverAssets.installNames()`, or download it with `DbManager.installAsset()` from a
   manifest's new `assets` list. `UnisolverAssets.ensureInstalled()` no longer returns `namesPath`.
3. **Manifest entries carry their license.** Tiers and assets may list `license` and
   `attribution`; `DbTier` and `DbAsset` expose them.
4. **Failures are fast.** FOV ladders now search in stages: the likeliest rung first with
   the brightest 28 centroids, the next rungs with the brightest 24, a 100 ms all-centroid
   probe of the first rung, then the rest. On 47 real phone frames the same 44 solve, the
   three without stars fail in 1.7 s instead of 10–16 s, p90 drops from 272 ms to 184 ms,
   and edge cases between rungs went from 3–11 s to 0.5–1.4 s. The new `thorough` option
   (Rust `SolveOptions`, Flutter `SolveOptionsDto`, C `opts_json`, `solvecli --thorough`)
   appends the previous exhaustive search. `SolveOptionsDto` gains the `thorough` field.
5. **Outlines for extended objects.** The DSO catalog now carries OpenNGC's hand-drawn
   outlines (up to three brightness levels) for about 190 nebulae, clusters and cloud
   complexes, including twelve regions new to the catalog such as the Orion, Rho Ophiuchi
   and Cygnus X complexes, the Vela SNR and the LMC. Annotations return them projected to
   pixels (`DsoAnnotationDto.outlines`, C/Rust `outlines`), and outlined objects are kept
   regardless of `dsoMaxMag`. New options `dsoOutlines` (default on) and `maxOutlineLevel`
   (default 3); `AnnotateOptionsDto` gains both fields. The example app and
   `solvecli --annotate-dir` draw them. The catalog grows from 528 KB to 771 KB; files
   written by older versions still load.
6. **The tetra3rs copy is a patch queue.** `third_party/tetra3` is now generated from the
   pinned upstream release (`third_party/tetra3.lock`) plus `git format-patch` files in
   `third_party/tetra3-patches/`. `cargo xtask upstream check` verifies it byte for byte (it
   runs in the local gate and CI), and `edit` / `export` / `sync` change the patches or rebase
   them onto a new upstream release (docs/upstream.md). Upstream's CLAUDE.md, CONTRIBUTING.md
   and .gitignore are no longer vendored.
7. **Prebuilt C libraries.** GitHub releases carry `unisolver-cabi-vX.Y.Z-<platform>.zip` for
   macOS (universal), Linux x86_64 and Windows x86_64 and aarch64: the header, the dynamic and
   static libraries and the licenses, plus the names pack with its notice and `SHA256SUMS`
   (docs/releasing.md).
8. **The macOS dylib's install name is `@rpath/libunisolver_cabi.dylib`.** It used to be the
   absolute path the library was built at, so a copied dylib did not load without
   `install_name_tool`.

## 2026-09-27 — Repository baseline

The state of the engine when this repository was opened, summarized.

1. **Blind plate solving on phone photos and astro frames.** tetra3rs pattern matching with
   aspect-aware FOV ladders, header hints (FITS/XISF) that only reorder the ladder, rungs
   clamped to the database range, and extraction profiles for compressed phone images (σ10),
   clean sensors (σ5) or both. 44 of 47 real phone frames solve (the three failures have no
   stars), p50 17 ms end to end.
2. **Image input**: FITS (including planar colour), XISF (zlib/lz4/zstd, byte shuffling),
   PNG, JPEG and TIFF, 8/16-bit and float, with headers treated as hints.
3. **Several database tiers**: `SolverPool` routes a frame to the tier that can solve it and
   falls back across tiers, extracting once. Databases use the UNISOLV2 container, which
   memory-maps the pattern table (a deep database stays around 124 MB resident instead of
   1.1 GB).
4. **Database acquisition**: `DbManager` fetches a manifest, downloads with resume, verifies
   sha256, decompresses as a stream and registers the tier with the pool.
5. **Annotation as data**: catalog stars, IAU named stars, deep-sky objects (OpenNGC, with
   position angles), the sun, moon and planets (topocentric moon within 0.04° of astropy)
   and satellites (TLE + SGP4), each with pixel coordinates and per-layer availability.
6. **Tracking and calibration**: a previous attitude as a hint takes the fast matching path;
   multi-frame calibration fits radial or polynomial distortion (11.3 px → 1.4 px RMSE on
   real data).
7. **Three surfaces**: the Flutter plugin (iOS, Android, macOS, Windows), a C ABI with a
   generated header, including direct pixel-buffer input, and the Rust crate.
8. **Upstream**: tetra3rs v0.13.0 vendored with three recorded patches and a drift check.
