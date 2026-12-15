# Changelog

All notable changes to `zentiff` are documented here. Format follows
[Keep a Changelog](https://keepachangelog.com/); this project adheres to
semantic versioning.

## [Unreleased]

- With the `zencodec` feature, select lossless TIFF compression through fixed,
  adaptive, or native effort. `Fastest` decode limits the encoder to uncompressed
  or PackBits strips. `codec::TiffCustomParams` pins compression, sample
  prediction, and BigTIFF layout. Resolved operating points describe and replay
  the settings that reach the writer.

- Zeroed allocation helpers request allocator-zeroed storage while preserving allocation errors and infallible failure handling.

### Changed

- `encode` checks its stop a second time, once the pixels are gathered, before image-tiff compresses and writes them in one call (2 polls per encode at 64x48 and 512x384, run 53b).
- Workspace builds use the image-tiff fork at `10a3b6b2` (the libtiff parity round), and zentiff requires Rust 1.99 (the fork's minimum). The fork adds LZMA, LERC, PixarLog, NeXT, CCITT RLEW, ThunderScan and JBIG (with differential layers), follows libtiff on IFD loops, SGILog, 24-bit samples and Predictor, and decodes old-style JPEG; see its CHANGES.md. Inventory model: Predictor is read only for LZW, Deflate, LZMA, Zstandard and PixarLog (libtiff ignores it for the others, and so does the fork now); FillOrder's value also matters for CCITT RLEW and JBIG. Old-style JPEG (compression 6) pages are refused for now: the inventory cannot yet account for their table data, which zenmeta's `jpeg_table` walk rule (zencodec PR 168) will locate; until the fork bump they failed in image-tiff, so nothing that decoded stops decoding.
- Workspace builds use the image-tiff fork at `0219e709`: sparse chunks (byte count 0, written by GDAL) decode as zeros instead of the bytes at their offset, tiled planar and floating-point-predictor border tiles, Group 3 2D, Modified Huffman and Group 3 without EOLs, CCITT wider than 65,535 pixels and Group 4 strips without EOFB, YCbCr subsampling without JPEG (including border tiles), a default for a missing PhotometricInterpretation, and `Decoder::new` reading IFD0 with 0.11.3's value limits (the IFD0 1 MiB regression is gone). On tiff-conformance `valid/`, dscf0013.tif and ycbcr-cat.tif now decode, and testfax3_bug54_1dnoEOL.tif matches libtiff. Inventory model: T4Options is read for Group 3, a missing PhotometricInterpretation is accepted with 1 or 3 color samples, YCbCrCoefficients and ReferenceBlackWhite are read for YCbCr.
- The fuzz crate no longer patches `fax` to a local checkout; crates.io fax 0.3.0 has the fixes it was waiting for.

- Workspace builds use the lilith/image-tiff fork at `da9f8647`, which now carries upstream through PR 415. Of the tiff-conformance corpus, 144 files now decode with `--all-features` against 104 before, and none stopped decoding. The 40 new ones include palette files (with `_palette`; output matches tifffile's indices and colormap `>> 8` on all 7), CIE LogL/LogLuv (SGILog), extended and odd bit depths (2/4/10/12/14/24-bit), CCITT Group 3 variants, and tiled pages whose offsets sit in the strip tags (libtiff's tile detection). Upstream also added 16-bit CIELab and old-style LZW, which the corpus does not cover. Published zentiff still builds against crates.io tiff 0.11.3.
- `derive_tiff_limits` sets image-tiff's `ifd_value_size` to `decoding_buffer_size`. tiff 0.11.3 never enforced that limit; the fork caps raw value bytes at it (1 MiB by default), which would have dropped ICC profiles and XMP packets over 1 MiB. IFD0's own tags are parsed by `Decoder::new` before `with_limits` and keep the 1 MiB default, so a BigTIFF with more than 131,072 tile offsets fails to open in workspace builds until zentiff can use `Decoder::open` (not in 0.11.3). See `docs/GEOTIFF_PYRAMIDS.md`.
- The inventory model follows the new image-tiff: FillOrder is read on every page (its value matters only for CCITT), a page is tiled when it has TileWidth or TileLength and takes tile offsets from the strip tags when it lacks TileOffsets, RowsPerStrip is read only for strips, ColorMap is read and validated for palette pages, LogL/LogLuv are known photometrics, SGILog overrides SampleFormat, and out-of-line values are checked against `ifd_value_size` as well as the in-memory bound.

### Added

- 12-bit JPEG pages (Compression 7, BitsPerSample 12; gray, RGB, YCbCr) decode through zenjpeg with the `zenjpeg` feature, to samples in their native 0-4095 range held in u16 (as zentiff holds other 9-16-bit samples and as libtiff returns them). zenjpeg is pinned to `cf7b051b` (12-bit and lossless decoding, its `extended-jpeg` feature, now enabled), and the zenanalyze patch it needed before is gone. Against libtiff 4.7.2 built on libjpeg-turbo 3.2.0, 44 of 46 generated 12-bit JPEG TIFFs (gray, RGB, 4:2:0 YCbCr; strips and tiles; q30/75/95; 37x23 and 129x67) decode sample-identical once libtiff's own dropped sample is set aside: its 12-bit reader never writes the last sample of a row with an odd sample count (tif_jpeg.c packs `width * components / 2` pairs; djpeg agrees with zentiff there). The other two are 12-bit gray streams whose IDCT overshoots far past 4095: libjpeg-turbo wraps those samples to 0, zenjpeg clamps them to 4095 (reported to zenjpeg). Test: `tests/jpeg_12bit.rs` (lossless 12-bit JPEG written in the test, exact round trip through strips, padded tiles and shared JPEGTables).
- `zenjpeg` feature (in `all-codecs`): JPEG pages (Compression 7) with 8-bit gray, RGB or YCbCr samples decode through zenjpeg, byte-identical to libtiff with libjpeg-turbo (YCbCr converted to RGB as libtiff's JPEGCOLORMODE_RGB does). Measured on 64 JPEG TIFFs (4:4:4, 4:2:2, 4:2:0; q30/75/95; strips and tiles; odd sizes; gray; RGB photometric; the four tiff-conformance JPEG files): all byte-identical, where image-tiff's zune-jpeg path is off by up to 4 levels. Other JPEG pages still use image-tiff. Needs zenjpeg 0.9.0 and zenanalyze 0.2.0, patched in by the workspace from git until they are released; zentiff cannot publish with this feature until then. Test: `tests/jpeg_libjpeg_turbo.rs`.

- `docs/GEOTIFF_PYRAMIDS.md`: GeoTIFF 1.1, COG 1.0 and pyramid conventions, reference implementations, the zencodec hooks, and a stepwise plan for level, region, range-driven and COG support.

### Fixed

- Provision and explicitly mount tiff-conformance before i686 inventory tests;
  missing corpus input remains a failure.

- Default prediction admits F32 Gray/RGB/RGBA by selecting TIFF floating-point
  prediction instead of integer horizontal differencing (issue #52). Explicit
  unpredicted encoding and the existing GrayAlpha workaround are preserved.


- With the `zenjpeg` feature, a stop that zenjpeg raised inside a JPEG page came back as a decode error ("JPEG chunk i: …"), so its reason was lost. It is now `Stopped(reason)`. `tests/pulse.rs::jpeg_pages::a_jpeg_page_keeps_the_reason_at_every_poll` fails on the previous code and passes now, and removing the fix's match arm makes it fail again (run 53b, cell A and mutation M3).
- YCbCr pages decoded as RGB without conversion: every YCbCr TIFF, JPEG-in-TIFF included, had wrong colors (up to 251 levels off). They are now converted with YCbCrCoefficients and ReferenceBlackWhite (TIFF 6.0 section 21) and match libtiff within 1 level (JPEG within 4, a JPEG decoder difference). Tests: `tests/color_spaces.rs`.
- Associated alpha (ExtraSamples 1) was labelled straight; it is now labelled premultiplied in both decode output and probe descriptors. CMYK with associated alpha is reported unsupported.
- Lab pages were returned as RGB; they are now an unsupported-feature error.
- The ICC profile tag is written with field type UNDEFINED, as ICC.1 Annex B requires, instead of BYTE.

- A CICP-only source whose colour needs a profile outside the always-built set (PQ, HLG) was written with no ICC, so readers took it as sRGB. The `zencodec` feature now enables `zenpixels-convert/icc-db`, which serves a profile for every assigned H.273 pair without a CMS, and an encode that still can't get one fails instead of writing the pixels unlabelled. Test: `pq_cicp_only_source_synthesizes_a_pq_icc`.

- Keep inventory part-count failures as a typed `InventoryError` with the
  shared `Resource(Limits(InventoryParts))` category. Synchronize the shared
  contract revision with the other metadata consumers.

### Added
- Incremental decode: `dyn_incremental_decoder` returns zencodec's
  `WholeFileIncremental` and the decode capabilities declare `incremental`, so
  the zencodec-io drivers (files, streams, async sources) serve TIFF.
  `HeaderReady` comes as soon as a prefix probes; rows come from
  `push_decoder` once the whole file is offered. A seekable binding that reads
  only the strips and tiles a decode needs is a follow-up. `tests/sansio.rs`
  runs the testkit's incremental contract on encoder-written RGB8, RGBA8,
  1×1 gray and RGB16 files.
- Default-off `inventory` feature reusing the TIFF walker in zenmeta. The
  configured decode job reports structural inventory and its capability only
  when compiled in; disabled calls return `UnsupportedOperation::Inventory`.
  This is new relative to crates.io zentiff 0.1.2. Reuses PR 30 (`601682d3`)
  implementation, corpus/oracle tests and minimized regression bytes (`d042afee`).
- Temporary pinned zencodec/zenmeta development dependency for the replacement
  metadata PRs; no zenifd or pipeline dependency and no zenmeta types in codec
  signatures. Existing queued changes below remain separate release concerns.
- **`tests/fuzz_regression.rs` — the committed crash corpus is now actually
  replayed.** `fuzz/regression/` has carried four minimized seeds
  (`fuzz_decode/`: one crash and the two BigTIFF/GDAL OOM repros;
  `fuzz_decode_limits/`: one crash) with **no harness anywhere in the crate** —
  nothing fed them back through `zentiff::decode` or `zentiff::probe`, so they
  were decoration, not a gate. (The sibling crates `zenpdf` and `zensvg` each
  had one; `zentiff` was the hole.) The new test walks the corpus recursively —
  the seeds live one level down, in a per-discovering-target subdirectory — and
  replays **every seed through every one of the three fuzz entry points**
  (`fuzz_decode`, `fuzz_decode_limits`, `fuzz_probe`), each body mirroring its
  `fuzz/fuzz_targets/*.rs` counterpart: 4 seeds x 3 targets = 12 invocations,
  0.02 s, on stable, so it rides a normal `cargo test` with no nightly. All
  four seeds pass — none still reproduces a crash. It cannot pass vacuously: the
  seed count is **pinned** to the four tracked seeds rather than merely required
  to be non-zero, a missing or unreadable corpus directory is a hard failure
  (never a skip — a skip is how a lost corpus reports green), and the count it
  checks is produced inside the same filter that does the walking, so it cannot
  drift from what actually ran. The guard mirrors the `min_seeds` /
  `RegressionReport` shape of the shared `zenutils-fuzz` crate, kept in-file
  rather than depended on until that API is released; migration is then an
  import swap with the call chain unchanged. Mutation-verified, each failing
  only as intended and each restored: renaming `fuzz/regression/` fails with
  "does not exist"; emptying it fails with "yielded 0 seed(s) … 4 went missing";
  deleting the single `fuzz_decode_limits/` seed fails with "1 seed(s) went
  missing" (which also proves the subdirectory recursion is live); and a
  deliberately panicking target is caught and reported with seed path, byte
  count and target name, proving the replay is not vacuous.

### Fixed
- Inventory retains the first cancellation reason observed during traversal,
  including timeouts from a token that later reports no cancellation.
- Inventory regression coverage now checks the decoder’s architecture-dependent
  3 MB ICC retention under a 64 MiB limit, plus a 6 MB ICC value dropped on
  both 32-bit and 64-bit targets. No decoder or inventory behavior changes.
- Preserve typed limit and unsupported-operation causes in `TiffError::source`,
  so shared error helpers can recover details through native and dynamic dispatch.
- Sub-byte unpackers return `TiffError::Truncated` instead of index-panicking
  on a strip buffer shorter than the IFD dims imply; `probe()` runs under the
  default decode limits; EXIF scalar-list writer checks bytes before reserving
  (zenextras#3).

### QUEUED BREAKING CHANGES
<!-- Breaking changes that will ship together in the next major (or minor for 0.x) release.
     Add items here as you discover them. Do NOT ship these piecemeal — batch them. -->
- Requires zencodec `>=0.2.0`, the Pulse contract. `TiffEncodeJob` and `TiffDecodeJob` implement `with_pulse(SharedPulse)`; `with_stop` is zencodec's deprecated default, which wraps the token in `StopOnly`.
- **zencodec trait `type Error` changed from `At<TiffError>` to
  `At<zencodec::CodecError>`** on all six zencodec trait impls in `codec`
  (`TiffEncoderCodecConfig`, `TiffEncodeJob`, `TiffCodecEncoder`,
  `TiffDecoderCodecConfig`, `TiffDecodeJob`, `TiffCodecDecoder`) — the Pattern B
  envelope migration (zencodec PR #116, unpublished, pinned via
  `[patch.crates-io]`/git-rev dev-dep until 0.1.26 ships). `TiffError` is still
  the detail error reachable via `CodecError::detail()` / `find_cause`; native
  functions (`zentiff::decode`/`zentiff::encode`, not behind the `zencodec`
  feature) are unaffected — they still return `whereat::At<TiffError>` directly.
- `TiffError::Unsupported(String)` split by origin: bitstream-feature gaps
  (unknown TIFF compression/color-type/predictor, from the `tiff` crate's own
  decoder or an optional feature not compiled in) now use
  `TiffError::UnsupportedFeature(String)`; the `zencodec`-only bridge for
  `zencodec::UnsupportedOperation` now reuses the `Unsupported` name but with a
  typed payload (`Unsupported(zencodec::UnsupportedOperation)`, was a
  stringified message). Four encode-side "unsupported compression/pixel format"
  sites (caller's own encode request, not incoming bitstream) moved to the
  existing `InvalidInput(String)` instead.
- Added `TiffError::Truncated(String)` (genuine `io::ErrorKind::UnexpectedEof`,
  distinguished from the generic `Decode(String)`) and
  `TiffError::IntSizeOverflow` (unit variant; was folded into
  `LimitExceeded("image dimensions exceed platform limits")`) — both
  `#[non_exhaustive]`-additive but the `IntSizeError` conversion path changed
  variant. Added `TiffError::Limit(zencodec::LimitExceeded)` (`zencodec`-gated),
  used by the `codec` module's `ResourceLimits` enforcement in place of a
  stringified `LimitExceeded` for those call sites — preserves the
  `zencodec::LimitKind` for categorization; the native (zencodec-independent)
  decode-config cap checks still use the stringified `LimitExceeded(String)`.
  `TiffError` now implements `zencodec::CategorizedError` (`zencodec`-gated),
  mapping every variant to the new origin-first `ErrorCategory`
  (`Image`/`Request`/`Resource`/`Policy`/`Lifecycle`/`Io`/`Internal`).
- Removed the public `impl From<whereat::At<zenpixels::BufferError>> for TiffError`.
  It flattened the trace (`TiffError::Buffer(e.decompose().0)`); callers that relied
  on `?`/`From` to convert an `At<BufferError>` directly to a bare `TiffError` should
  use `.map_err_at(TiffError::from)` (the bare `From<BufferError>` impl stays, and
  this preserves the trace). `At<BufferError>` → `At<TiffError>` via `?` is unchanged
  (whereat's blanket conversion uses the bare `From<BufferError>`).

### Added
- Decode now honors `zencodec::AllocPreference` (3-mode, per-site) for the
  untrusted-IFD-sized allocations. The full-image pixel output, plane-interleave
  scratch, channel-adjust / palette-expand / CMYK conversion buffers, and
  sub-byte unpack buffers default to the fallible `try_reserve` path (graceful
  `TiffError::LimitExceeded` on OOM); a crate-local `AllocPref` mirror keeps the
  decode core feature-agnostic, lowered from
  `ResourceLimits::prefer_fallible_allocations` at the `zencodec` decode
  boundary. `AllocPreference::Infallible` forces the faster `vec!` /
  `with_capacity` path; `CodecDefault` (the direct `decode()` default) is
  unchanged behavior. Added `checked_mul` overflow guards on the dim-derived
  buffer sizes. All three modes decode byte-identically (new
  `fallible_alloc_decode_matches_default` test + 7 `alloc_util` unit tests).
- **Decode peak-memory model calibrated against a heaptrack sweep**
  (`benchmarks/tiff_decode_mem_2026-06-23.tsv`, produced by the new
  `examples/mem_probe.rs` marginal-WS + heaptrack probe):
  - The `max_memory_bytes` decode guard now bounds the **combined peak** with a
    measured path factor — **1×** the W·H·Bpp output for 8-bit interleaved
    Gray/GrayA/RGB/RGBA (image-tiff's decode buffer is moved into the output) and
    **2×** for CMYK/palette/16-bit/sub-byte conversions (source + converted dest
    held concurrently) — plus a ~512 KiB fixed scratch. The old check counted only
    the output buffer, so a conversion decode could peak at ~2× the configured cap
    without being rejected; it now is.
  - `DecoderConfig::estimate_decode_resources` (zencodec feature) reports `typ` ≈
    1× output (common direct path) and `peak_max` ≈ 2× output (conversion bound),
    each + scratch; `ThreadingInformation::SERIAL`.
- `zencodec` integration now overrides `EncoderConfig::estimate_encode_resources`
  with a codec-aware (single-threaded) estimate: peak ≈ input buffer + output
  (~input bytes uncompressed, less for deflate/lzw/packbits) + a ~1 MB per-strip
  predictor/compress scratch; `ThreadingInformation::SERIAL`. This is an
  uncalibrated structural estimate (no heaptrack model yet) — gated behind the
  `zencodec` feature.
- `sweep`: trained-scalar-head + compute-budget surface (VARIANT_GENERATION
  patterns 17–18), all additive/public (the `sweep` module is in default
  features, no `__expert` gate). `compute_tier(&SweepVariant) -> u8` returns an
  ordinal compute-cost proxy — TIFF carries **no continuous effort/level dial**
  (DEFLATE's level is pinned upstream), so the tier is the compression-method
  ladder in ascending CPU cost: `Uncompressed`=0 (memcpy), `PackBits`=1
  (byte-RLE), `Lzw`=2 (dictionary), `Deflate`=3 (LZ77 + Huffman entropy); the
  `Predictor` folds in as **+0**. `SweepAxes::scalar_dense()` densely covers
  that compute axis (every compiled method, default predictor/layout) — with no
  scalar knob to ladder, the method ladder *is* the dense sweep.
  `plan_constrained(axes, compute_limit, max_deviations)` is `plan()` plus an
  optional compute-tier ceiling (cells over the limit are dropped and their ids
  recorded in the new `SweepPlan::compute_tier_skipped` — no silent caps) and a
  deviation-scope filter (present for cross-codec API uniformity even though
  TIFF's space is shallow). `plan()` now delegates to
  `plan_constrained(axes, None, None)` — its signature is unchanged. 3 new tests.
- `examples/heaptrack_decode.rs`: a reusable heaptrack/valgrind harness that
  decodes a TIFF from bytes via `zentiff::decode(..)` in a loop, for profiling
  heap-allocation behaviour. There is no committed TIFF fixture, so it synthesizes
  a 1024×1024 RGB8 TIFF once (via the `tiff` dev-dependency encoder) and decodes it
  8×; a TIFF path + iteration count can be passed. Driven by `just heaptrack-decode`.
  Profiled result is **healthy**: ~58 allocations per decode of a 1.05 MP image
  (O(small constant) — IFD/tag parse in `image-tiff`, not per-strip or per-pixel),
  peak heap 7.2 MiB (~2.4× the 3 MiB RGB8 output, O(image)), and the leaked count
  is pinned at 1 process static across 2/8/16 iterations (no per-decode leak, no
  unbounded growth). `examples/**` added to the package `include`.

### Changed
- deps: `zencodec = "0.1.26"` and `zencodec-testkit = "0.1.0"` from crates.io;
  the workspace-root `[patch.crates-io]` 44ca7927 git-rev pin and the git-rev
  testkit dev-dep are dropped. No source change — the two-level
  `ErrorCategory` taxonomy was already implemented against the pre-release.
- **deps: migrate to published `zencodec 0.1.24` estimate API; drop git-rev
  patch.** Removed the temporary `[patch.crates-io] zencodec = { git, rev =
  "0f71295" }` from the `zenextras` workspace root now that `zencodec 0.1.24` is
  on crates.io. Migrated the `estimate_encode_resources` mapping in
  `zentiff/src/codec.rs` for the refined `ResourceEstimate`: `new(peak,
  wall_ms: u64)` (was `f32`), `with_peak_max(max)` (the `min` arg is gone), and
  dropped the removed `with_output_bytes`. `cargo update -p zencodec` pulled
  published 0.1.24.
- `TiffDecodeConfig` doc comment now states the default `max_pixels` as 120 MP
  (admits ~108 MP photos), matching `DEFAULT_MAX_PIXELS` (`120_000_000`); the
  doc had lagged the constant at the old 100 MP figure. Memory/width/height
  defaults unchanged.
- Docs: README overhaul — CI badge retargeted to the `zenextras` workflow; split
  a CI-badge-only `README.crates.md` (`readme = "README.crates.md"`) with
  absolute links + a refreshed crosslink footer; `repository` set to the
  `zenextras` monorepo; corrected README prose that lagged the code (GrayAlpha
  encode is Gray + `ExtraSamples`, not RGBA-widened; `with_max_memory` bounds the
  combined decode peak) and documented `__expert`, the `sweep` module, and
  Fidelity-resolves-to-`Lossless`.

### Removed
- `impl From<whereat::At<zenpixels::BufferError>> for TiffError` (the README
  trace-loss anti-pattern — it called `.decompose().0`, discarding the
  `BufferError`'s location frames). The bare `From<zenpixels::BufferError>`
  impl is retained; see QUEUED BREAKING CHANGES for the migration.

### Fixed
- **Preserve the `BufferError` trace across the `PixelBuffer` boundary.** The 6
  decode sites that build a `PixelBuffer` (`PixelBuffer::from_vec(...)` for the
  RGB8/RGBA8/RGBA16/RGBAF32/RGB paths) used `.map_err(|e| at!(TiffError::from(e)))`,
  which routed `e: At<BufferError>` through the now-deleted `From<At<_>>` impl
  (`decompose().0` dropped the frames) and then created a fresh single-frame
  `At`. They now use `.map_err_at(TiffError::from)`, which maps the inner bare
  `BufferError` via `From<BufferError>` while keeping the original `At` trace
  frames. The 12 other `at!(TiffError::from(e))` sites wrap bare errors
  (`tiff::TiffError`, `enough::StopReason`) — those correctly create the first
  frame and are unchanged.
- **`catch_unwind` widened over the entire `image-tiff` interaction (#8).** The
  panic guard in `decode` previously wrapped only the pixel-decode closure, so
  the pre-flight dimension/colortype/tag reads (which hit `image-tiff`'s
  IFD/strip-offset metadata layer first) ran *outside* the guard — a crafted
  IFD could panic before any pixel work and unwind out of the decoder. The
  guard now covers the whole sequence: opening the decoder, applying limits,
  reading dimensions/colortype, validating limits, extracting metadata, the
  pixel decode, and the colormap read. `probe` gained the same guard. A caught
  panic maps to `TiffError::Decode` as before. Non-breaking (no API change).
- **image-tiff intrinsic `Limits` forwarded from the decode config (#8).** The
  `decode` config's `max_memory_bytes` now tightens `image-tiff`'s
  `decoding_buffer_size`/`intermediate_buffer_size` (never loosens them past
  its 256 MiB/128 MiB defaults), so an inflated strip/tile count can't allocate
  large intermediates underneath the pixel/memory cap.
- **Encode no longer drops all metadata.** The `zencodec` encode path stored the
  requested `Metadata` in an unused field and never wrote it, so ICC/EXIF/XMP/
  orientation were silently stripped on encode (and on any decode→encode
  round-trip). The encoder now embeds ICC (tag 34675), XMP (tag 700), and
  orientation (tag 274 in IFD0).
- **EXIF blob is decomposed into native TIFF IFDs, not just round-tripped.** An
  embedded EXIF blob is itself a mini-TIFF (header → IFD0 → EXIF sub-IFD via
  0x8769 → optional GPS sub-IFD via 0x8825). The encoder now walks the whole tree
  and routes each level to the output's native IFDs: IFD0 descriptive tags
  (Make/Model/Copyright/DateTime/…) → output IFD0; the EXIF sub-IFD's tags →
  native EXIF sub-IFD (tag 34665); the GPS sub-IFD's tags → native GPS sub-IFD
  (tag 34853). The previous re-emitter parsed only the blob's IFD0 and dumped it
  all into one 34665 sub-IFD — correct for a TIFF-origin round-trip but, for a
  foreign (JPEG/WebP/PNG-origin) blob, it dropped the real EXIF/GPS tags behind
  the pointers and misrouted IFD0 descriptive tags into the EXIF sub-IFD. Decode
  now also folds IFD0 descriptive tags back into the re-extracted blob so a
  round-trip stays faithful. Residual: EXIF `UNDEFINED` (type 7) entries are
  written with the `BYTE` (type 1) code — the value bytes are identical and
  `tiff 0.11.3` has no raw-UNDEFINED writer.

### Added
- `docs(readme)`: correct the decode-support table — CMYK/CMYKA float input
  decodes to `RGBAF32`, not only `RGBA8`/`RGBA16` (matches `decode.rs`
  `descriptor_for`).
- Color-emit lowering on encode: `resolve_color_emit` runs against the TIFF
  capabilities (no CICP carrier), synthesizing an ICC profile from a CICP-only
  source's primaries via `zenpixels-convert` (and embedding nothing for the sRGB
  default). `EncodeJob::with_policy` is now honored.
- Encode capabilities now advertise `icc` / `exif` / `xmp` (still no `cicp`);
  decode capabilities advertise `multi_image` (multi-page TIFF is reported).
- `zenpixels-convert` as an optional dependency, enabled by the `zencodec` feature.
- zencodec adapter now honors `OrientationHint` (adapter-only; native decode API
  unchanged). `Preserve` (default) keeps stored-orientation pixels and reports
  the stored dims + intrinsic EXIF `Orientation` tag; `Correct` /
  `CorrectAndTransform(o)` / `ExactTransform(o)` physically bake the resolved
  orientation into the decoded buffer via `zenpixels_convert::orient` and report
  the display dims + `Orientation::Identity`. `probe`/`output_info` report
  consistently with `decode` under each hint. image-tiff has no native
  orientation bake, so the rotation is done in the adapter (f5b5459).

### Changed
- Bump `zencodec` dependency to 0.1.21; add `zenpixels-convert` 0.2.13 (gated
  under the `zencodec` feature) for orientation baking and ICC-from-CICP
  synthesis (f5b5459).

## [0.1.2] - 2026-04-17

### Changed
- Bump `zencodec` dependency to 0.1.19 (release prep)

## [0.1.1] - 2026-04-10

### Fixed
- Catch panics from the `fax` crate on malformed CCITT Group 4 data so decode returns an error instead of aborting (6963024).
- Rescue an OOM finding into the fuzz regression corpus (cf490b5).

### Changed
- Bump `zencodec` dependency to 0.1.13 (a80049d).
- Gitignore tooling noise and tighten the published package file set (8e3902a).

### Added
- R2-backed fuzz corpus management with `CORPUS.md` describing the workflow (b40075d).

## [0.1.0] - 2026-04-07

### Added
- Initial release of `zentiff`: TIFF decoder and encoder built on `image-tiff` with `zencodec` integration, resource limits, and metadata extraction (3182c61).
- `decode.rs` with strip/tile TIFF decoding, CCITT Group 3/4 bi-level support, and zero-trust resource gating.
- `encode.rs` TIFF writer covering common photometric interpretations and compression schemes.
- `codec.rs` implementing the `zencodec` encode/decode traits.
- `error.rs` with structured error types.
- Integration test suites: `corpus_decode.rs`, `metadata.rs`, `roundtrip.rs`, `zencodec_integration.rs`.
- Fuzz targets (`fuzz_decode`, `fuzz_decode_limits`, `fuzz_probe`) with a TIFF format dictionary and seeded regression crashes.
- GitHub Actions CI (`ci.yml`) and nightly fuzz workflow (`fuzz.yml`).

[Unreleased]: https://github.com/imazen/zenextras/compare/zentiff-v0.1.1...HEAD
[0.1.1]: https://github.com/imazen/zenextras/compare/zentiff-v0.1.0...zentiff-v0.1.1
[0.1.0]: https://github.com/imazen/zenextras/releases/tag/zentiff-v0.1.0
