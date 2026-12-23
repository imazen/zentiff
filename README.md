# zentiff [![crates.io](https://img.shields.io/crates/v/zentiff?style=flat-square)](https://crates.io/crates/zentiff) [![docs.rs](https://img.shields.io/docsrs/zentiff?style=flat-square)](https://docs.rs/zentiff/latest/zentiff/) ![MSRV 1.93](https://img.shields.io/badge/MSRV-1.93-blue?style=flat-square)

<!-- crates.io:skip-start -->
<img alt="" width="32" height="32" src="https://raw.githubusercontent.com/imazen/zentiff/main/assets/icon.svg">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://www.imazen.io/badges/zentiff-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="https://www.imazen.io/badges/zentiff-light.svg">
  <img alt="Zentiff support and platform status" src="https://www.imazen.io/badges/zentiff.svg">
</picture>
<!-- crates.io:skip-end -->

Read and write Classic TIFF and BigTIFF from Rust using native-format
[zenpixels](https://docs.rs/zenpixels) buffers. Zentiff includes its TIFF and
CCITT backends and supports decode limits, metadata, and cancellation.

## Quick start

```toml
[dependencies]
zentiff = "0.2"
enough = "0.4.5"
```

```rust
use enough::Unstoppable;
use zentiff::{TiffDecodeConfig, TiffEncodeConfig, decode, encode, probe};

fn reencode(tiff: &[u8]) -> zentiff::Result<Vec<u8>> {
    let info = probe(tiff)?;
    println!("{} × {}", info.width, info.height);

    let image = decode(tiff, &TiffDecodeConfig::default(), &Unstoppable)?;
    encode(
        &image.pixels.as_view(),
        &TiffEncodeConfig::default(),
        &Unstoppable,
    )
}
```

`probe` reads image information without decoding pixels. `decode` reads the
first image in stored orientation. `encode_into` writes to a
caller-provided buffer. The native encoder defaults to LZW.

## Images, pages, and regions

- Decode grayscale, RGB, YCbCr, alpha, and CMYK TIFFs with integer or
  floating-point samples, subject to the format and compression in the file.
  Palette expansion is available with `_palette`. Lab output is unsupported.
- Gray and RGB preserve signed and unsigned 8/16/32/64-bit integers and
  IEEE 16/32/64-bit floats. Unsigned 9–15 and 17–31 bit values use
  right-aligned codes in U16 and U32 words.
- Use `TiffDecodeConfig::default().with_native_samples(true)` to keep sub-byte
  codes and CMYK inks. This option rejects layouts requiring conversion,
  including palettes, YCbCr, WhiteIsZero, and ambiguous extra channels.
  The default expands sub-byte values to U8, converts inks and YCbCr for
  display, and omits an unspecified fourth RGB sample.
- Encode full-width Gray, RGB, and CMYK samples with optional alpha in all
  eleven numeric types. The writer records associated and straight alpha
  with `ExtraSamples` and embeds the active ICC profile.
  Opaque alpha is written at full opacity. The writer records pending
  pixel orientation without rotating the raster. Conflicting nonidentity
  orientations on pixels and metadata return an error.
- Round-trip unsigned 1–7, 9–15 and 17–31 bit samples with native decode
  and encode. Use right-aligned codes in U8, U16 and U32 respectively.
  Each packed row has its own padding. The writer disables prediction
  for packed samples and rejects narrow-range signals.
  For 24-bit integers, zentiff and LibTIFF use file byte order. Readers
  that unpack these as an MSB-first bit stream, including tifffile with
  imagecodecs, can swap the outer bytes in little-endian TIFFs.
- Enable `collections` and register `collection::TiffCollectionFactory` with
  zencodec to enumerate pages and SubIFDs, decode an image by ID, or encode a
  multipage TIFF with `collection::encode_pages`.
- With `collections`, `decode_region` takes a positional `ReadAt` source, a
  zero-based main IFD index, and a rectangle in stored coordinates. It reads
  intersecting strips or tiles for byte-aligned chunky gray or RGB with optional alpha
  compressed with none, LZW, Deflate, or PackBits.

## Metadata and limits

`TiffInfo` includes resolution, orientation, ICC, EXIF, XMP, and IPTC. EXIF
preserves raw values and rebases EXIF, GPS, and Interop directory offsets.
`TiffInfo::metadata_warnings()` reports values that could not be retained.

With `zencodec`, the adapter supports orientation handling, lossless effort
settings, and policy-controlled metadata emission. `inventory` exposes byte
ranges through the configured decode job. Encoding can carry ICC, XMP,
orientation, and supported EXIF fields in native TIFF directories.

Use `TiffDecodeConfig` to set bounds on dimensions, pixel count, and estimated
peak decode memory. The estimate includes intermediate storage. On encode,
the zencodec adapter checks the estimated input and working storage against
`max_memory_bytes` and limits output growth to the remaining budget and
`max_output_bytes`. The memory estimate is not a process RSS limit.

Decode and encode accept an `enough::Stop` for cooperative cancellation
and return `whereat::At<TiffError>` with source context. Encoding targets
128 KiB of input per strip, with a minimum of one row. PackBits uses one
row per strip. LZW uses up to 64 KiB for its stream output buffer, plus
the dictionary.

Deflate, WebP, buffered Zstandard and both JPEG paths receive the caller's
stop token directly. LZW and PackBits check between blocks. CCITT Group 3
and 4 check between rows and during compressed input. Streaming Zstandard
checks on block refills and output reads. LZMA checks during streaming I/O.
A wide row or a call into LERC can still delay cancellation.

## Feature flags

| Feature | Availability | Purpose |
|---|---|---|
| `default` | Default | Enables `std`, `deflate`, and `lzw` |
| `std` | Enabled by `default` | Enables `deflate`, `fax`, `jpeg`, and `lzw` |
| `deflate`, `lzw` | Enabled by `std` | Read and write Deflate and LZW compression |
| `fax` | Enabled by `std` | Decode CCITT compression |
| `jpeg` | Enabled by `std` | Decode JPEG pages with zenjpeg, including native 12-bit samples |
| `zenjpeg` | Selectable | Compatibility alias for `std`, which enables `jpeg` |
| `jpeg-legacy` | Opt in | Enable `jpeg` and decode old-style JPEG with zenjpeg |
| `lzma`, `lerc` | Opt in | LZMA and LERC decoding |
| `webp`, `zstd` | Opt in | WebP and Zstandard decoding through zenwebp and zenzstd |
| `zstd-safe-rust` | Opt in | Streaming Zstandard decoder for large chunks when `zstd` is disabled |
| `all-codecs` | Opt in | Enable Deflate, CCITT, both JPEG paths, LZW, LZMA, LERC, WebP, and zenzstd |
| `zencodec`, `inventory`, `collections` | Opt in | Codec traits, byte-range inventory, and page and region APIs |
| `_palette`, `__expert` | Opt in | Palette expansion and encoder parameters for calibration |

Zentiff always links Rust's standard library.

The default JPEG path handles WhiteIsZero gray, CMYK, separate-plane RGB,
and RGB with an extra sample. It reads each tile's JPEG header when the encoded
color space differs from the TIFF photometric tag.

Enable `jpeg-legacy` for 8-bit old-style JPEG (compression 6). Zentiff
reconstructs each JPEG stream from the interchange stream or external
tables and the strip or tile data. Interchange streams require a valid
length tag. Zentiff applies TIFF's YCbCr coefficients
and reference levels when converting to RGB. Separate-plane old-style
color JPEG is unsupported. Both JPEG features use zenjpeg, so enabling
`jpeg-legacy` no longer selects a different decoder for modern pages.

Both Zstandard features use zenzstd. With `zstd-safe-rust` alone, the
decoder streams strips and tiles and bounds their history window. When
both features are enabled, `zstd` takes precedence. LERC always needs
the entire unwrapped blob.

## Upgrading from 0.1.2

Match `TiffInfo::color_type` against `zentiff::TiffColorType`. Update shared
pixel and codec types to zenpixels 0.6 and zencodec 0.2. Match file-format
limitations with `TiffError::UnsupportedFeature`. Rust 1.93 or newer is
required. See the [changelog](https://github.com/imazen/zentiff/blob/main/CHANGELOG.md).

### Production supply chain

The package includes the image-tiff and CCITT fax source trees. Zentiff,
zenflate, zenjpeg, zenyuv, and weezl forbid unsafe Rust. Zenflate is built
with its checked implementation. Archmage and magetypes supply SIMD
primitives. CI checks those codec crates and the locked inventory of
support crates, including half and bytemuck.

Optional codecs use zenwebp, zenzstd, lzma-rust2 and lerc-rs. The default
features omit old-style JPEG, LZMA and LERC. TIFF LZW, LZMA, and LERC have no Zen replacement.

## License

The wrapper uses [AGPL-3.0-only](https://github.com/imazen/zentiff/blob/main/zentiff/LICENSE)
or the [Imazen commercial license](https://www.imazen.io/pricing), with
commercial options starting at $1. The vendored [image-tiff](https://github.com/imazen/zentiff/blob/main/LICENSE)
and [fax](https://github.com/imazen/zentiff/blob/main/fax/LICENSE) source trees
retain their MIT licenses and notices. [Upstream source and revisions](https://github.com/imazen/zentiff/blob/main/UPSTREAM.md)

Development includes AI-assisted contributions.

## Part of the Imazen Ecosystem

| | |
|:--|:--|
| **Codecs** ¹ | [zenjpeg] · [zenpng] · [zenwebp] · [zengif] · [zenavif] · [zenjxl] · [zenjxl-decoder] · [jxl-encoder] · [zenbitmaps] · **zentiff** |
| Internals & compression | [rav1d-safe] · [zenavif-parse] · [zenavif-serialize] · [zenav1-svt] · [zenflate] · [zenzstd] · [zenhash] |
| Processing & color | [zenresize] · [zenquant] · [zenblend] · [zenfilters] · [zensally] · [zentone] · [zenpixels] · [zenpixels-convert] · [linear-srgb] · [garb] · [zenyuv] · [lcms] |
| Pipeline, metrics & ML | [zenpipe] · [zencodec] · [zencodecs] · [zenlayout] · [zennode] · [zenwasm] · [zensim] · [zensim-regress] · [fast-ssim2] · [butteraugli] · [zenanalyze] · [zenpredict] · [zenpicker] · [zenanalyze-api] · [imazen-26] |
| Rust foundations | [archmage] · [magetypes] · [magemath] · [enough] · [how-far] · [how-far-really] · [whereat] · [zenbench] · [winarm-cpufeatures] · [cargo-copter] · [cargo-read] |
| Products & catalog | [Imageflow] ([.NET][imageflow-dotnet] · [Node][imageflow-node] · [Go][imageflow-go]) · [Imageflow Server] · [ImageResizer] (C#) · [All 80+ crates & support tiers](https://www.imazen.io/open-source) · [All Products Pack](https://www.imazen.io/pricing) |

<sub>¹ 100% safe, pure-Rust codecs</sub>

[Imazen Open Source](https://www.imazen.io/open-source) · [All Products Pack ($1+)](https://www.imazen.io/pricing) · [imazen](https://github.com/imazen) · [Lilith](https://github.com/lilith) · [lib.rs/~lilith](https://lib.rs/~lilith)

[zenjpeg]: https://github.com/imazen/zenjpeg
[zenpng]: https://github.com/imazen/zenpng
[zenwebp]: https://github.com/imazen/zenwebp
[zengif]: https://github.com/imazen/zengif
[zenavif]: https://github.com/imazen/zenavif
[zenjxl]: https://github.com/imazen/zenjxl
[zenjxl-decoder]: https://github.com/imazen/zenjxl-decoder
[jxl-encoder]: https://github.com/imazen/jxl-encoder
[zenbitmaps]: https://github.com/imazen/zenbitmaps
[rav1d-safe]: https://github.com/imazen/rav1d-safe
[zenavif-parse]: https://github.com/imazen/zenavif
[zenavif-serialize]: https://github.com/imazen/zenavif
[zenav1-svt]: https://github.com/imazen/zenav1-svt
[zenflate]: https://github.com/imazen/zenflate
[zenzstd]: https://github.com/imazen/zenzstd
[zenhash]: https://github.com/imazen/zenhash
[zenresize]: https://github.com/imazen/zenresize
[zenquant]: https://github.com/imazen/zenquant
[zenblend]: https://github.com/imazen/zenblend
[zenfilters]: https://github.com/imazen/zenpipe
[zensally]: https://github.com/imazen/zensally
[zentone]: https://github.com/imazen/zentone
[zenpixels]: https://github.com/imazen/zenpixels
[zenpixels-convert]: https://github.com/imazen/zenpixels
[linear-srgb]: https://github.com/imazen/linear-srgb
[garb]: https://github.com/imazen/garb
[zenyuv]: https://github.com/imazen/zenjpeg
[lcms]: https://github.com/imazen/lcms
[zenpipe]: https://github.com/imazen/zenpipe
[zencodec]: https://github.com/imazen/zencodec
[zencodecs]: https://github.com/imazen/zenpipe
[zenlayout]: https://github.com/imazen/zenpipe
[zennode]: https://github.com/imazen/zennode
[zenwasm]: https://github.com/imazen/zenwasm
[zensim]: https://github.com/imazen/zensim
[zensim-regress]: https://github.com/imazen/zensim
[fast-ssim2]: https://github.com/imazen/fast-ssim2
[butteraugli]: https://github.com/imazen/butteraugli
[zenanalyze]: https://github.com/imazen/zenanalyze
[zenpredict]: https://github.com/imazen/zenanalyze
[zenpicker]: https://github.com/imazen/zenanalyze
[zenanalyze-api]: https://github.com/imazen/zenanalyze
[imazen-26]: https://github.com/imazen/imazen-26
[archmage]: https://github.com/imazen/archmage
[magetypes]: https://github.com/imazen/archmage
[magemath]: https://github.com/imazen/archmage
[enough]: https://github.com/imazen/enough
[how-far]: https://github.com/imazen/how-far
[how-far-really]: https://github.com/imazen/how-far
[whereat]: https://github.com/lilith/whereat
[zenbench]: https://github.com/imazen/zenbench
[winarm-cpufeatures]: https://github.com/imazen/winarm-cpufeatures
[cargo-copter]: https://github.com/imazen/cargo-copter
[cargo-read]: https://github.com/imazen/cargo-read
[Imageflow]: https://github.com/imazen/imageflow
[Imageflow Server]: https://github.com/imazen/imageflow-dotnet-server
[ImageResizer]: https://github.com/imazen/resizer
[imageflow-dotnet]: https://github.com/imazen/imageflow-dotnet
[imageflow-node]: https://github.com/imazen/imageflow-node
[imageflow-go]: https://github.com/imazen/imageflow-go
