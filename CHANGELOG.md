# Changelog

<!-- Enable the badge after the first standalone GitHub release.
[![Commits since latest release](https://img.shields.io/github/commits-since/imazen/zentiff/latest?style=flat-square)](https://github.com/imazen/zentiff/releases/latest)
-->

## [Unreleased]

- `jpeg-legacy` enables `jpeg` and uses zenjpeg for 8-bit old-style JPEG
  strips and tiles. It supports cancellation during decoding. Modern JPEG
  pages now use the same decoder under either feature, which can change
  rounding for callers that previously enabled only `jpeg-legacy`.
- `zstd-safe-rust` streams Zstandard strips and tiles through zenzstd
  when `zstd` is disabled. It bounds the history window and expanded bytes,
  checks cancellation on refills and verifies checksums at end of frame.

### QUEUED BREAKING CHANGES

<!-- Record changes that need a future breaking release here. -->

## [0.2.0] - 2026-12-16

Zentiff moves to [imazen/zentiff](https://github.com/imazen/zentiff). The
published crate now includes the image-tiff fork and CCITT fax source, so
installing it from crates.io includes the codec fixes used in development.
The vendored code retains its MIT notices.

### TIFF behavior

- BigTIFF skips the full count and value fields for unknown field types, so
  subsequent entries stay aligned ([#14](https://github.com/imazen/zentiff/issues/14)).
- EXIF retains raw value bytes and types and rebases EXIF, GPS, and Interop
  offsets. Decode reports unreadable and over-budget metadata through
  `TiffInfo::metadata_warnings()` and the zencodec adapter
  ([#13](https://github.com/imazen/zentiff/issues/13),
  [#15](https://github.com/imazen/zentiff/issues/15)).
- Preserve grayscale color interpretation and exact integer sample depth,
  including when the zencodec adapter bakes orientation.
- Write explicit extra-sample types for RGBA and GrayAlpha, and preserve
  associated versus straight alpha on decode. GrayAlpha writes two samples
  per pixel. RGB with an unspecified fourth sample decodes to three channels.
- CCITT decoding builds with the standalone `fax` feature.
- Improved YCbCr, tiled planar, floating-point predictor, sparse strip/tile,
  and nonstandard sample-depth handling. Floating-point encoding supports
  TIFF floating-point prediction. The fork expands legacy compression and
  fax support, including LZMA, LERC, PixarLog, NeXT, ThunderScan, RLEW, JBIG,
  and additional Group 3/4 layouts.
- Deflate uses zenflate for reading and writing. The default JPEG path
  uses zenjpeg for 8-bit and 12-bit pages, including WhiteIsZero gray, CMYK,
  separate-plane RGB, and RGB with an extra sample. Select `jpeg-legacy`
  to reproduce the prior JPEG decoder output. Optional WebP and Zstandard
  use zenwebp and zenzstd.
- Enable `lzma` and `lerc` to decode those TIFF compression methods.
  Both are opt-in and included in `all-codecs`. Enable `_palette` for
  RGB8 palette expansion.

### Collections and codec integration

- The opt-in `collections` feature navigates pages and SubIFDs, decodes
  selected images, and writes multipage TIFFs. With the same feature,
  `decode_region` reads intersecting strips or tiles from a positional
  source for supported 8-bit gray and RGB pages
  ([#17](https://github.com/imazen/zentiff/issues/17)).
- The `inventory` feature reports byte ranges through the zencodec decode
  job. The adapter also offers whole-file incremental decoding, orientation
  handling, resource estimates, cancellation, and lossless effort settings.
- Honor metadata policies on encode. Write ICC profiles with the TIFF
  UNDEFINED type and route supported EXIF fields to native TIFF directories.
  Lower supported CICP color descriptions to ICC profiles for TIFF output.

### Upgrading

- `TiffInfo::color_type` uses `zentiff::TiffColorType`. Update matches that
  used `tiff::ColorType`, and handle future variants with a wildcard.
  The TIFF backend error conversion is internal.
- Update shared types to zenpixels 0.6 and zencodec 0.2. Consumers matching
  error variants should use the current `TiffError` categories and keep a
  wildcard arm. `TiffDecodeOutput` no longer provides `UnwindSafe` and
  `RefUnwindSafe`.
- The minimum supported Rust version is 1.93, required by the optional
  `zenjpeg` backend.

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

[Unreleased]: https://github.com/imazen/zentiff/commits/main
[0.2.0]: https://github.com/imazen/zentiff/releases
[0.1.2]: https://github.com/imazen/zenextras/releases/tag/zentiff-v0.1.2
[0.1.1]: https://github.com/imazen/zenextras/compare/zentiff-v0.1.0...zentiff-v0.1.1
[0.1.0]: https://github.com/imazen/zenextras/releases/tag/zentiff-v0.1.0
