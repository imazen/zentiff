//! TIFF decoding and probing.

// The pinned backend provides the compatibility names used below.
#![allow(deprecated)]

use crate::tiff;
use crate::tiff::decoder::ifd::Value;
use crate::tiff::tags::Tag;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use enough::Stop;
use whereat::at;
use zenpixels::{
    AlphaMode, BitPacking, ChannelOrder, ColorOrigin, ColorSpace, IccColorSpace, PixelBuf,
    PixelFormat, Primaries, RenderingIntent, SampleLayout, SampleType, SignalRange, StorageSample,
    Transfer,
};

use crate::alloc_util::{AllocPref, vec_with_capacity, vec_zeroed};

use crate::error::{Result, TiffError};

#[path = "exif.rs"]
mod exif;
#[cfg(feature = "collections")]
#[path = "region.rs"]
pub(crate) mod region;

/// An enumeration over supported color types and their bit depths
#[derive(Copy, PartialEq, Eq, Debug, Clone, Hash)]
#[non_exhaustive]
pub enum TiffColorType {
    /// Pixel is grayscale
    Gray(u8),

    /// Pixel contains R, G and B channels
    RGB(u8),

    /// Pixel is an index into a color palette
    Palette(u8),

    /// Pixel is grayscale with an alpha channel
    GrayA(u8),

    /// Pixel is RGB with an alpha channel
    RGBA(u8),

    /// Pixel is CMYK
    CMYK(u8),

    /// Pixel is CMYK with an alpha channel
    CMYKA(u8),

    /// Pixel is YCbCr
    YCbCr(u8),

    /// Pixel is CIE L*a*b* (ICC LAb)
    Lab(u8),

    /// Pixel has multiple bands/channels
    Multiband { bit_depth: u8, num_samples: u16 },
}
impl TiffColorType {
    /// The number of bits used to store each sample.
    pub fn bit_depth(&self) -> u8 {
        match *self {
            TiffColorType::Gray(b)
            | TiffColorType::RGB(b)
            | TiffColorType::Palette(b)
            | TiffColorType::GrayA(b)
            | TiffColorType::RGBA(b)
            | TiffColorType::CMYK(b)
            | TiffColorType::CMYKA(b)
            | TiffColorType::YCbCr(b)
            | TiffColorType::Lab(b)
            | TiffColorType::Multiband { bit_depth: b, .. } => b,
        }
    }

    /// The number of samples in each representation of a single color.
    pub fn num_samples(&self) -> u16 {
        match *self {
            TiffColorType::Gray(_) => 1,
            TiffColorType::RGB(_) => 3,
            TiffColorType::Palette(_) => 1,
            TiffColorType::GrayA(_) => 2,
            TiffColorType::RGBA(_) => 4,
            TiffColorType::CMYK(_) => 4,
            TiffColorType::CMYKA(_) => 5,
            TiffColorType::YCbCr(_) => 3,
            TiffColorType::Lab(_) => 3,
            TiffColorType::Multiband { num_samples, .. } => num_samples,
        }
    }
}

impl TiffColorType {
    fn from_tiff(color: tiff::ColorType) -> Self {
        match color {
            tiff::ColorType::Gray(bits) => Self::Gray(bits),
            tiff::ColorType::RGB(bits) => Self::RGB(bits),
            tiff::ColorType::Palette(bits) => Self::Palette(bits),
            tiff::ColorType::GrayA(bits) => Self::GrayA(bits),
            tiff::ColorType::RGBA(bits) => Self::RGBA(bits),
            tiff::ColorType::CMYK(bits) => Self::CMYK(bits),
            tiff::ColorType::CMYKA(bits) => Self::CMYKA(bits),
            tiff::ColorType::YCbCr(bits) => Self::YCbCr(bits),
            tiff::ColorType::Lab(bits) => Self::Lab(bits),
            tiff::ColorType::Multiband {
                bit_depth,
                num_samples,
            } => Self::Multiband {
                bit_depth,
                num_samples,
            },
        }
    }
}

impl TiffInfo {
    pub(crate) fn pending_orientation(&self) -> zenpixels::Orientation {
        self.orientation
            .and_then(|n| u8::try_from(n).ok())
            .and_then(zenpixels::Orientation::from_exif)
            .unwrap_or_default()
    }

    /// Values of the TIFF ExtraSamples tag in stored channel order.
    pub fn extra_samples(&self) -> &[u16] {
        &self.extra_samples
    }

    fn read_layout<R: std::io::Read + std::io::Seek>(
        decoder: &mut tiff::decoder::Decoder<R>,
        width: u32,
        height: u32,
        color_type: TiffColorType,
    ) -> Result<Self> {
        let mut info = Self {
            width,
            height,
            channels: color_type.num_samples(),
            bit_depth: color_type.bit_depth(),
            color_type,
            is_float: false,
            is_signed: false,
            metadata_warnings: Vec::new(),
            icc_profile: None,
            exif: None,
            xmp: None,
            iptc: None,
            resolution_unit: None,
            x_resolution: None,
            y_resolution: None,
            dpi: None,
            orientation: None,
            compression: None,
            photometric: None,
            samples_per_pixel: None,
            page_count: None,
            page_name: None,
            extra_samples: Vec::new(),
            other_inks: false,
            jpeg_rgb: false,
            pyramid: false,
            primary_pages: 0,
        };

        info.compression = read_u16_tag(decoder, Tag::Compression);
        info.jpeg_rgb = cfg!(feature = "jpeg")
            && info.compression == Some(7)
            && matches!(color_type, TiffColorType::YCbCr(_))
            && read_u16_tag(decoder, Tag::PlanarConfiguration) != Some(2);
        info.photometric = read_u16_tag(decoder, Tag::PhotometricInterpretation);
        info.samples_per_pixel = read_u16_tag(decoder, Tag::SamplesPerPixel);
        info.channels = info.samples_per_pixel.unwrap_or(1);
        info.extra_samples = decoder
            .find_tag_unsigned_vec::<u16>(Tag::ExtraSamples)
            .map_err(|e| at!(TiffError::from_tiff(e)))?
            .unwrap_or_default();
        let formats = decoder
            .find_tag_unsigned_vec::<u16>(Tag::SampleFormat)
            .map_err(|e| at!(TiffError::from_tiff(e)))?
            .unwrap_or_default();
        // SGILog decompresses directly into IEEE single precision.
        info.is_float =
            formats.first() == Some(&3) || matches!(info.compression, Some(34676 | 34677));
        info.is_signed = !info.is_float && formats.first() == Some(&2);
        if matches!(color_type, TiffColorType::CMYK(_) | TiffColorType::CMYKA(_)) {
            info.other_inks = read_u16_tag(decoder, Tag::Unknown(332)).unwrap_or(1) != 1
                || read_u16_tag(decoder, Tag::Unknown(334)).unwrap_or(4) != 4;
        }
        Ok(info)
    }

    /// Warnings about embedded metadata that could not be read or retained.
    pub fn metadata_warnings(&self) -> &[String] {
        &self.metadata_warnings
    }
}

/// TIFF image metadata from decoding.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct TiffInfo {
    metadata_warnings: Vec<String>,

    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Number of channels per pixel in the source.
    pub channels: u16,
    /// Bits per channel in the source.
    pub bit_depth: u8,
    /// Source color type from the TIFF decoder.
    pub color_type: TiffColorType,
    /// Whether the source uses floating-point samples.
    pub is_float: bool,
    /// Whether the source uses signed integer samples.
    pub is_signed: bool,

    // --- Embedded metadata ---
    /// ICC color profile (Tag 34675).
    pub icc_profile: Option<Vec<u8>>,
    /// Raw EXIF sub-IFD bytes, re-serialized from the EXIF IFD (Tag 34665 pointer).
    pub exif: Option<Vec<u8>>,
    /// XMP metadata (Tag 700).
    pub xmp: Option<Vec<u8>>,
    /// IPTC-NAA metadata (Tag 33723).
    pub iptc: Option<Vec<u8>>,

    // --- Physical dimensions ---
    /// Resolution unit (Tag 296): 1 = no unit, 2 = inch, 3 = centimeter.
    pub resolution_unit: Option<u16>,
    /// X resolution as a rational (numerator, denominator) (Tag 282).
    pub x_resolution: Option<(u32, u32)>,
    /// Y resolution as a rational (numerator, denominator) (Tag 283).
    pub y_resolution: Option<(u32, u32)>,
    /// DPI computed from resolution tags. Both values are in dots-per-inch
    /// (centimeter resolution is converted). `None` if resolution unit is
    /// absent or "no unit" (1).
    pub dpi: Option<(f64, f64)>,

    // --- Orientation ---
    /// EXIF orientation (Tag 274): values 1-8. `None` if not present.
    pub orientation: Option<u16>,

    // --- Image properties ---
    /// Compression method (Tag 259).
    pub compression: Option<u16>,
    /// Photometric interpretation (Tag 262).
    pub photometric: Option<u16>,
    /// Samples per pixel (Tag 277).
    pub samples_per_pixel: Option<u16>,

    // --- Multi-page ---
    /// Number of IFDs (pages/frames) in the file.
    pub page_count: Option<u32>,
    /// Page name (Tag 285). `None` if not present.
    pub page_name: Option<alloc::string::String>,
    /// Explicit ExtraSamples values, in sample order.
    extra_samples: Vec<u16>,
    other_inks: bool,
    jpeg_rgb: bool,
    pub(crate) pyramid: bool,
    pub(crate) primary_pages: u32,
}

/// TIFF decode output.
#[derive(Debug)]
#[non_exhaustive]
pub struct TiffDecodeOutput {
    /// Decoded pixel data.
    pub pixels: PixelBuf,
    /// Image metadata.
    pub info: TiffInfo,
}

/// Decode configuration for TIFF operations.
///
/// Controls resource limits. The default is safe for general use:
/// 120 MP pixel count (admits ~108 MP photos), 4 GiB memory, no individual
/// width/height limits.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct TiffDecodeConfig {
    /// Maximum total pixels (width * height). `None` = no limit.
    pub max_pixels: Option<u64>,
    /// Maximum memory allocation in bytes. `None` = no limit.
    pub max_memory_bytes: Option<u64>,
    /// Maximum image width. `None` = no limit.
    pub max_width: Option<u32>,
    /// Maximum image height. `None` = no limit.
    pub max_height: Option<u32>,
    /// Per-site allocation fallibility preference for the untrusted-sized
    /// decode buffers. Crate-internal; lowered from
    /// `zencodec::ResourceLimits::prefer_fallible_allocations` at the
    /// `zencodec` decode boundary. Defaults to
    /// [`AllocPref::CodecDefault`] (existing behavior) on every public
    /// constructor, so the direct `decode()` API is unchanged.
    pub(crate) alloc_pref: AllocPref,
    pub(crate) native_samples: bool,
    pub(crate) extra_output: bool,
}

impl TiffDecodeConfig {
    /// Default maximum pixel count: 120 million (admits 108 MP phone stills).
    pub const DEFAULT_MAX_PIXELS: u64 = 120_000_000;

    /// Default maximum memory: 4 GiB.
    pub const DEFAULT_MAX_MEMORY: u64 = 4 * 1024 * 1024 * 1024;

    /// No resource limits. Caller takes responsibility.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            max_pixels: None,
            max_memory_bytes: None,
            max_width: None,
            max_height: None,
            alloc_pref: AllocPref::CodecDefault,
            native_samples: false,
            extra_output: false,
        }
    }

    /// Require the stored sample values and channel roles. Unpack short unsigned
    /// codes into the low bits of each word and retain CMYK inks. Return
    /// [`TiffError::UnsupportedFeature`] for layouts requiring conversion or
    /// ambiguous channel roles. This does not undo lossy compression.
    #[must_use]
    pub const fn with_native_samples(mut self, native: bool) -> Self {
        self.native_samples = native;
        self
    }

    /// Set maximum pixel count (width * height).
    #[must_use]
    pub const fn with_max_pixels(mut self, max: u64) -> Self {
        self.max_pixels = Some(max);
        self
    }

    /// Set maximum memory allocation in bytes.
    #[must_use]
    pub const fn with_max_memory(mut self, max: u64) -> Self {
        self.max_memory_bytes = Some(max);
        self
    }

    /// Set maximum image width.
    #[must_use]
    pub const fn with_max_width(mut self, max: u32) -> Self {
        self.max_width = Some(max);
        self
    }

    /// Set maximum image height.
    #[must_use]
    pub const fn with_max_height(mut self, max: u32) -> Self {
        self.max_height = Some(max);
        self
    }

    #[track_caller]
    pub(crate) fn validate(
        &self,
        width: u32,
        height: u32,
        bytes_per_pixel: u32,
        peak_factor: u64,
    ) -> Result<()> {
        if let Some(max_w) = self.max_width
            && width > max_w
        {
            return Err(at!(TiffError::LimitExceeded(alloc::format!(
                "width {width} exceeds limit {max_w}"
            ))));
        }
        if let Some(max_h) = self.max_height
            && height > max_h
        {
            return Err(at!(TiffError::LimitExceeded(alloc::format!(
                "height {height} exceeds limit {max_h}"
            ))));
        }
        if let Some(max_px) = self.max_pixels {
            let pixels = width as u64 * height as u64;
            if pixels > max_px {
                return Err(at!(TiffError::LimitExceeded(alloc::format!(
                    "pixel count {pixels} exceeds limit {max_px}"
                ))));
            }
        }
        if let Some(max_mem) = self.max_memory_bytes {
            // Measured peak working set (heaptrack sweep,
            // benchmarks/tiff_decode_mem_2026-06-23.tsv): the output buffer times
            // the decode path factor — 1× for 8-bit interleaved formats (image-tiff's
            // decode buffer is moved into the output) and 2× for CMYK/palette/16-bit/
            // sub-byte conversions (source + converted dest held concurrently) — plus a
            // small fixed scratch. This is the combined peak, so the cap is honest about
            // the conversion paths that the old output-only check under-counted ~2×.
            let output =
                (u64::from(width) * u64::from(height)).saturating_mul(u64::from(bytes_per_pixel));
            let peak = output
                .saturating_mul(peak_factor)
                .saturating_add(DECODE_SCRATCH_BYTES);
            if peak > max_mem {
                return Err(at!(TiffError::LimitExceeded(alloc::format!(
                    "estimated peak memory {peak} bytes exceeds limit {max_mem}"
                ))));
            }
        }
        Ok(())
    }
}

impl Default for TiffDecodeConfig {
    fn default() -> Self {
        Self {
            max_pixels: Some(Self::DEFAULT_MAX_PIXELS),
            max_memory_bytes: Some(Self::DEFAULT_MAX_MEMORY),
            max_width: None,
            max_height: None,
            alloc_pref: AllocPref::CodecDefault,
            native_samples: false,
            extra_output: false,
        }
    }
}

/// Derive `image-tiff`'s intrinsic decoder `Limits` from this config so that
/// inflated strip/tile counts cannot allocate large intermediate buffers
/// underneath our final pixel/memory cap.
///
/// We start from `image-tiff`'s defaults (256 MiB decode buffer, 128 MiB
/// intermediate buffer, 1 MiB per-IFD value) and only *tighten* the two
/// buffers toward `max_memory_bytes` — never loosen. The per-IFD value limit
/// follows the decode buffer (see the note in the body). A single decoding/intermediate buffer
/// should never exceed the whole-image memory budget. The validated
/// whole-image raster has a separate allocation limit.
pub(crate) fn derive_tiff_limits(config: &TiffDecodeConfig) -> tiff::decoder::Limits {
    let mut limits = tiff::decoder::Limits::default();
    if let Some(max_mem) = config.max_memory_bytes {
        // Saturate to usize so we never widen past the platform limit on 32-bit.
        let cap = usize::try_from(max_mem).unwrap_or(usize::MAX);
        limits.decoding_buffer_size = limits.decoding_buffer_size.min(cap);
        limits.intermediate_buffer_size = limits.intermediate_buffer_size.min(cap);
    }
    // tiff 0.11.3 never enforced `ifd_value_size`; newer image-tiff checks
    // each out-of-line value's raw bytes against it (1 MiB by default), which
    // would drop ICC profiles and XMP packets over 1 MiB. Tie it to the
    // decoding buffer instead: the in-memory bound image-tiff also applies
    // (`decoding_buffer_size / size_of::<Value>()` elements) is the stricter
    // of the two, so no allocation grows.
    limits.ifd_value_size = limits.decoding_buffer_size;
    limits
}

fn open_decoder<R: std::io::Read + std::io::Seek>(
    reader: R,
    limits: tiff::decoder::Limits,
) -> Result<tiff::decoder::Decoder<R>> {
    // Apply the budget before parsing IFD0, including its strip/tile tables.
    let mut decoder = tiff::decoder::Decoder::open(reader)
        .map_err(|e| at!(TiffError::from_tiff(e)))?
        .with_limits(limits);
    decoder
        .next_image()
        .map_err(|e| at!(TiffError::from_tiff(e)))?;
    Ok(decoder)
}

/// Called after checking pixel count, dimensions and peak memory. Only
/// the final raster allocation may exceed the backend's 256 MiB default.
fn raster_limits(width: u32, height: u32, bpp: usize) -> Result<tiff::decoder::Limits> {
    let decoding_buffer_size = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(bpp))
        .ok_or_else(|| at!(TiffError::IntSizeOverflow))?;
    Ok(tiff::decoder::Limits {
        decoding_buffer_size,
        ..Default::default()
    })
}

/// Compute DPI from resolution values and unit.
///
/// Returns `None` if unit is absent, "no unit" (1), or denominators are zero.
fn compute_dpi(
    unit: Option<u16>,
    x_res: Option<(u32, u32)>,
    y_res: Option<(u32, u32)>,
) -> Option<(f64, f64)> {
    let unit = unit?;
    // Unit 1 = no absolute unit, so DPI is not meaningful.
    if !(2..=3).contains(&unit) {
        return None;
    }
    let (xn, xd) = x_res?;
    let (yn, yd) = y_res?;
    if xd == 0 || yd == 0 {
        return None;
    }
    let x = xn as f64 / xd as f64;
    let y = yn as f64 / yd as f64;
    if unit == 3 {
        // Centimeters → inches (1 inch = 2.54 cm)
        Some((x * 2.54, y * 2.54))
    } else {
        Some((x, y))
    }
}

/// Read a RATIONAL tag as (numerator, denominator).
fn read_rational<R: std::io::Read + std::io::Seek>(
    decoder: &mut tiff::decoder::Decoder<R>,
    tag: Tag,
) -> Option<(u32, u32)> {
    match decoder.find_tag(tag) {
        Ok(Some(Value::Rational(n, d))) => Some((n, d)),
        // Some encoders store resolution as u32_vec [num, denom]
        Ok(Some(val)) => {
            if let Ok(v) = val.into_u32_vec()
                && v.len() == 2
            {
                return Some((v[0], v[1]));
            }
            None
        }
        _ => None,
    }
}

/// Read an unsigned u16 tag value.
fn read_u16_tag<R: std::io::Read + std::io::Seek>(
    decoder: &mut tiff::decoder::Decoder<R>,
    tag: Tag,
) -> Option<u16> {
    decoder.find_tag_unsigned::<u16>(tag).unwrap_or_default()
}

/// Read a byte-array tag (ICC profile, XMP, IPTC).
fn read_bytes_tag<R: std::io::Read + std::io::Seek>(
    decoder: &mut tiff::decoder::Decoder<R>,
    tag: Tag,
    name: &str,
    warnings: &mut Vec<String>,
) -> Option<Vec<u8>> {
    match decoder
        .find_tag(tag)
        .and_then(|value| value.map(Value::into_u8_vec).transpose())
    {
        Ok(Some(v)) if !v.is_empty() => Some(v),
        Ok(_) => None,
        Err(error) => {
            warnings.push(alloc::format!("TIFF {name} metadata omitted ({error})"));
            None
        }
    }
}

/// Read an ASCII string tag.
fn read_ascii_tag<R: std::io::Read + std::io::Seek>(
    decoder: &mut tiff::decoder::Decoder<R>,
    tag: Tag,
) -> Option<String> {
    match decoder.get_tag_ascii_string(tag) {
        Ok(s) if !s.is_empty() => Some(s),
        _ => None,
    }
}

fn image_flags<R: std::io::Read + std::io::Seek>(decoder: &mut tiff::decoder::Decoder<R>) -> u32 {
    decoder
        .find_tag_unsigned(Tag::NewSubfileType)
        .ok()
        .flatten()
        .unwrap_or_else(|| u32::from(read_u16_tag(decoder, Tag::SubfileType) == Some(2)))
}

/// Summarize the main IFD chain and restore the initial directory.
fn summarize_pages<R: std::io::Read + std::io::Seek>(
    decoder: &mut tiff::decoder::Decoder<R>,
    info: &mut TiffInfo,
    inspect_supplements: bool,
    cancel: &dyn Stop,
) -> Result<()> {
    let mut count = 0u32;
    loop {
        count = count.saturating_add(1);
        if inspect_supplements {
            let flags = image_flags(decoder);
            info.pyramid |= flags & 1 != 0;
            info.primary_pages += u32::from(flags & 5 == 0);
            if !info.pyramid
                && let Ok(Some(value)) = decoder.find_tag(Tag::SubIfd)
                && let Ok(children) = value.into_ifd_vec()
            {
                info.pyramid = children.into_iter().take(4096).any(|child| {
                    decoder.read_directory(child).ok().is_some_and(|dir| {
                        let mut tags = decoder.read_directory_tags(&dir);
                        tags.find_tag(Tag::NewSubfileType)
                            .ok()
                            .flatten()
                            .and_then(|v| v.into_u32().ok())
                            .map_or_else(
                                || {
                                    tags.find_tag(Tag::SubfileType)
                                        .ok()
                                        .flatten()
                                        .and_then(|v| v.into_u32().ok())
                                        == Some(2)
                                },
                                |flags| flags & 1 != 0,
                            )
                    })
                });
            }
        }
        if !decoder.more_images() {
            break;
        }
        cancel.check().map_err(|e| at!(TiffError::from(e)))?;
        if decoder.next_image().is_err() {
            break;
        }
    }
    info.page_count = Some(count);
    if !inspect_supplements {
        info.primary_pages = count;
    }
    let _ = decoder.seek_to_image(0);
    Ok(())
}

/// Populates ICC, EXIF, XMP, IPTC, resolution, orientation, compression,
/// photometric, samples-per-pixel, page count, and page name.
fn extract_metadata<R: std::io::Read + std::io::Seek>(
    decoder: &mut tiff::decoder::Decoder<R>,
    info: &mut TiffInfo,
    metadata_limit: usize,
) {
    // Tag constants not defined in the tiff crate
    const TAG_XMP: Tag = Tag::Unknown(700);
    const TAG_IPTC: Tag = Tag::Unknown(33723);
    const TAG_PAGE_NAME: Tag = Tag::Unknown(285);

    // Byte-array metadata
    let warnings = &mut info.metadata_warnings;
    info.icc_profile = read_bytes_tag(decoder, Tag::IccProfile, "ICC", warnings);
    info.xmp = read_bytes_tag(decoder, TAG_XMP, "XMP", warnings);
    info.iptc = read_bytes_tag(decoder, TAG_IPTC, "IPTC", warnings);

    // EXIF sub-IFD
    info.exif = exif::read(decoder, metadata_limit, warnings);

    // Resolution
    info.resolution_unit = read_u16_tag(decoder, Tag::ResolutionUnit);
    info.x_resolution = read_rational(decoder, Tag::XResolution);
    info.y_resolution = read_rational(decoder, Tag::YResolution);
    info.dpi = compute_dpi(info.resolution_unit, info.x_resolution, info.y_resolution);

    // Orientation
    info.orientation = read_u16_tag(decoder, Tag::Orientation);

    // Page name
    info.page_name = read_ascii_tag(decoder, TAG_PAGE_NAME);
}

/// Probe TIFF metadata without decoding pixels.
#[track_caller]
pub fn probe(data: &[u8]) -> Result<TiffInfo> {
    probe_with_config(data, &TiffDecodeConfig::default(), &enough::Unstoppable)
}

pub(crate) fn probe_with_config(
    data: &[u8],
    config: &TiffDecodeConfig,
    cancel: &dyn Stop,
) -> Result<TiffInfo> {
    cancel.check().map_err(|e| at!(TiffError::from(e)))?;
    // Mirror `decode`: the entire image-tiff interaction (open + dimension /
    // colortype reads + metadata extraction) runs inside `catch_unwind`,
    // because a crafted IFD/strip-offset can panic in image-tiff's metadata
    // layer. A caught panic maps to a `TiffError::Decode`.
    let guarded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<TiffInfo> {
        let cursor = std::io::Cursor::new(data);
        let limits = derive_tiff_limits(config);
        let metadata_limit = limits.ifd_value_size;
        let mut decoder = open_decoder(cursor, limits)?;
        let (width, height) = decoder
            .dimensions()
            .map_err(|e| at!(TiffError::from_tiff(e)))?;
        let color_type = TiffColorType::from_tiff(
            decoder
                .colortype()
                .map_err(|e| at!(TiffError::from_tiff(e)))?,
        );

        let mut info = TiffInfo::read_layout(&mut decoder, width, height, color_type)?;
        extract_metadata(&mut decoder, &mut info, metadata_limit);
        summarize_pages(&mut decoder, &mut info, true, cancel)?;
        cancel.check().map_err(|e| at!(TiffError::from(e)))?;

        Ok(info)
    }));

    match guarded {
        Ok(inner) => inner,
        Err(_) => Err(at!(TiffError::Decode(
            "tiff decoder panicked on malformed data".into()
        ))),
    }
}

/// Decode the first frame of a TIFF file to pixels.
///
/// Gray and RGB (with optional alpha) retain their integer or IEEE sample
/// type. Unsigned 9–15 and 17–31 bit samples use right-aligned codes.
/// By default sub-byte codes expand to U8, CMYK converts to RGBA, YCbCr
/// converts to RGB, palettes expand to RGB8 with the palette feature, and
/// an unspecified fourth RGB sample is omitted. Use
/// [`TiffDecodeConfig::with_native_samples`] to forbid these conversions.
/// Orientation is reported without reordering pixels.
#[track_caller]
pub fn decode(
    data: &[u8],
    config: &TiffDecodeConfig,
    cancel: &dyn Stop,
) -> Result<TiffDecodeOutput> {
    decode_selected(data, config, cancel, None)
}

pub(crate) fn decode_selected(
    data: &[u8],
    config: &TiffDecodeConfig,
    cancel: &dyn Stop,
    first_ifd: Option<&[u8]>,
) -> Result<TiffDecodeOutput> {
    cancel.check().map_err(|e| at!(TiffError::from(e)))?;

    // The entire `image-tiff` interaction runs inside `catch_unwind`. TIFF is
    // notoriously panic-prone in the IFD/strip-offset metadata layer, so a
    // crafted file can panic while merely opening the decoder or reading
    // dimensions/colortype/tags — before any pixel decode. The guard therefore
    // wraps construction + `with_limits` + dimension/colortype reads + limit
    // validation + metadata extraction + the pixel decode + the colormap read.
    //
    // The closure returns a normal `Result` so error mapping and location
    // tracking work as before; `catch_unwind`'s outer `Err` means a panic was
    // caught and is mapped to a `TiffError::Decode`.
    let limits = derive_tiff_limits(config);
    let metadata_limit = limits.ifd_value_size;
    let guarded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Decoded> {
        let cursor = SelectedIfd {
            inner: std::io::Cursor::new(data),
            first_ifd,
        };
        let mut decoder = open_decoder(cursor, limits)?;
        let (width, height) = decoder
            .dimensions()
            .map_err(|e| at!(TiffError::from_tiff(e)))?;
        let color_type = TiffColorType::from_tiff(
            decoder
                .colortype()
                .map_err(|e| at!(TiffError::from_tiff(e)))?,
        );
        if matches!(color_type, TiffColorType::Lab(_)) {
            // image-tiff returns the L*a*b* samples as stored; there is no
            // conversion to RGB here, and passing them on as RGB would be
            // wrong colors.
            return Err(at!(TiffError::UnsupportedFeature(
                "Lab PhotometricInterpretation (L*a*b* samples are not converted to RGB)".into()
            )));
        }

        // Check limits before allocating.
        let output_bpp = output_bytes_per_pixel(color_type);
        let planar = read_u16_tag(&mut decoder, Tag::PlanarConfiguration) == Some(2);
        let peak_factor = if planar || config.extra_output {
            2
        } else {
            decode_peak_factor(color_type)
        };
        config.validate(width, height, output_bpp as u32, peak_factor)?;

        // Extract metadata before decoding pixels, because image reading
        // repositions the stream and may interfere with tag reads.
        let mut info = TiffInfo::read_layout(&mut decoder, width, height, color_type)?;
        extract_metadata(&mut decoder, &mut info, metadata_limit);
        if first_ifd.is_none() {
            summarize_pages(&mut decoder, &mut info, false, cancel)?;
        }

        let mut descriptor = descriptor_for_info(&info, config.native_samples)?;

        // image-tiff decodes old-style JPEG, but zentiff does not take it yet: its tables sit
        // at offsets the inventory's IFD walk cannot yet locate (zenmeta's `jpeg_table` rule,
        // zencodec PR 168), and every decoded byte must be accounted for there.
        if info.compression == Some(6) {
            return Err(at!(TiffError::UnsupportedFeature(
                "old-style JPEG (compression 6) is not decoded yet".into()
            )));
        }

        // The JPEG decoder returns TIFF samples, with YCbCr pages already converted to RGB.
        #[cfg(feature = "jpeg")]
        let jpeg = crate::jpeg::decode_page(&mut decoder, data, &info, config.alloc_pref, cancel)?;
        #[cfg(not(feature = "jpeg"))]
        let jpeg: Option<(tiff::decoder::DecodingResult, usize)> = None;
        #[cfg(all(feature = "jpeg", not(feature = "jpeg-legacy")))]
        if info.compression == Some(7) && jpeg.is_none() {
            return Err(at!(TiffError::UnsupportedFeature(
                "JPEG-in-TIFF page requires the jpeg-legacy feature".into()
            )));
        }
        // YCbCr samples from image-tiff need converting; zenjpeg already returned RGB, so its
        // pages never read YCbCrCoefficients / ReferenceBlackWhite.
        if info.jpeg_rgb && jpeg.is_none() {
            info.jpeg_rgb = false;
            descriptor = descriptor_for_info(&info, config.native_samples)?;
        }
        let ycbcr = match color_type {
            TiffColorType::YCbCr(bits) if jpeg.as_ref().is_none_or(|(_, planes)| *planes > 1) => {
                Some(YCbCrToRgb::from_tags(&mut decoder, bits)?)
            }
            _ => None,
        };

        #[cfg(feature = "fax")]
        let fax = if matches!(info.compression, Some(3 | 4)) {
            Some(crate::fax::decode(
                &mut decoder,
                data,
                &info,
                config,
                cancel,
            )?)
        } else {
            None
        };
        #[cfg(not(feature = "fax"))]
        let fax = None;

        let (result, num_planes) = match jpeg.or_else(|| fax.map(|result| (result, 1))) {
            Some(result) => result,
            None => {
                // Allocate all planes together. Keep the decoder's metadata
                // and per-chunk limits independent of the raster size.
                let mut result = tiff::decoder::DecodingResult::U8(Vec::new());
                let layout = decoder
                    .image_buffer_layout()
                    .map_err(|e| at!(TiffError::from_tiff(e)))?;
                result
                    .resize_to(&layout, &raster_limits(width, height, output_bpp)?)
                    .map_err(|e| at!(TiffError::from_tiff(e)))?;
                decoder
                    .read_image_bytes_with_stop(result.as_buffer(0).as_bytes_mut(), cancel)
                    .map_err(|e| at!(TiffError::from_tiff(e)))?;
                (result, layout.planes)
            }
        };

        let (is_float, is_signed) = result_format_flags(&result);
        if (is_float, is_signed) != (info.is_float, info.is_signed) {
            return Err(at!(TiffError::UnsupportedFeature(
                "decoded sample type disagrees with TIFF SampleFormat".into()
            )));
        }

        #[cfg(feature = "_palette")]
        let color_map = decoder
            .find_tag(Tag::ColorMap)
            .map_err(|e| at!(TiffError::from_tiff(e)))?
            .map(|v| v.into_u16_vec())
            .transpose()
            .map_err(|e| at!(TiffError::from_tiff(e)))?;
        #[cfg(not(feature = "_palette"))]
        let color_map: Option<Vec<u16>> = None;

        Ok((info, result, num_planes, color_map, ycbcr, descriptor))
    }));

    let (info, mut result, num_planes, color_map, ycbcr, descriptor) = match guarded {
        Ok(inner) => inner?,
        Err(_) => {
            return Err(at!(TiffError::Decode(
                "tiff decoder panicked on malformed data".into()
            )));
        }
    };

    let width = info.width;
    let height = info.height;
    let color_type = info.color_type;

    // Each planar scanline has its own final padding byte. Unpack the
    // planes as consecutive single-channel rows before interleaving.
    if info.bit_depth < 8
        && !matches!(color_type, TiffColorType::Palette(_))
        && let tiff::decoder::DecodingResult::U8(packed) = result
    {
        let (rows, channels) = if num_planes > 1 {
            let planes = u32::try_from(num_planes).map_err(|_| at!(TiffError::IntSizeOverflow))?;
            (
                height
                    .checked_mul(planes)
                    .ok_or_else(|| at!(TiffError::IntSizeOverflow))?,
                1,
            )
        } else {
            (height, color_type.num_samples())
        };
        let values = unpack_subbyte(
            &packed,
            (width, rows, channels),
            info.bit_depth,
            !config.native_samples,
            config.alloc_pref,
            cancel,
        )?;
        result = tiff::decoder::DecodingResult::U8(values);
    }

    // For planar images, interleave planes into contiguous pixel data.
    if num_planes > 1 {
        result = interleave_planes(
            result,
            width,
            height,
            num_planes,
            color_type,
            config.alloc_pref,
            cancel,
        )?;
    }

    if let Some(ycbcr) = ycbcr {
        ycbcr.convert(&mut result, cancel)?;
    }

    let pixels = convert_to_pixel_buffer(
        &info,
        result,
        color_map.as_deref(),
        config.alloc_pref,
        descriptor,
        cancel,
    )?;

    let mut pixels = if let Some(icc) = &info.icc_profile {
        let source = match &pixels.format().color() {
            ColorSpace::Icc { profile, .. } => profile.clone(),
            _ => Arc::from(icc.as_slice()),
        };
        pixels.with_origin(ColorOrigin::from_icc(source))
    } else {
        pixels
    };

    if let Some(depth) = measure_depth(&pixels, cancel)? {
        pixels.assume_claims(pixels.attached_claims().with_depth(depth));
    }
    cancel.check().map_err(|e| at!(TiffError::from(e)))?;
    Ok(TiffDecodeOutput {
        pixels: pixels.with_orientation(info.pending_orientation()),
        info,
    })
}

/// Verify exact depth in bounded blocks. The smallest depth on the first
/// block is a lower bound. Rounded sample grids need not nest, so if a later
/// block rules it out, check the next candidate against *all* blocks.
fn measure_depth(
    pixels: &PixelBuf,
    cancel: &dyn Stop,
) -> Result<Option<zenpixels::sample::ExactDepth>> {
    use zenpixels::{PixelRect, sample::ExactDepth};
    let view = pixels.as_view();
    const BLOCK: u32 = 65536;
    let w = view.width().clamp(1, BLOCK);
    let h = (BLOCK / w).min(view.height()).max(1);
    let rects = (0..view.height()).step_by(h as usize).flat_map(|y| {
        (0..view.width()).step_by(w as usize).map(move |x| {
            PixelRect::new(x, y, w.min(pixels.width() - x), h.min(pixels.height() - y))
        })
    });
    let Some(first) = rects.clone().next() else {
        return Ok(None);
    };
    let block = |rect| view.crop(rect).map_err(|e| e.map_error(TiffError::from));
    let Ok(prefix) = ExactDepth::measure(&block(first)?) else {
        return Ok(None);
    };
    if w == view.width() && h == view.height() {
        return Ok(Some(prefix));
    }
    let full = prefix.storage().bits();
    let depth = |c, a| ExactDepth::new(prefix.storage(), prefix.range(), c, a).ok();
    let minimum = |start, alpha| -> Result<u8> {
        'candidate: for bits in start..full {
            let Some(candidate) = (if alpha {
                depth(full, bits)
            } else {
                depth(bits, full)
            }) else {
                continue;
            };
            for rect in rects.clone().skip(usize::from(bits == start)) {
                cancel.check().map_err(|e| at!(TiffError::from(e)))?;
                if !candidate.holds_for(&block(rect)?).unwrap_or(false) {
                    continue 'candidate;
                }
            }
            return Ok(bits);
        }
        Ok(full)
    };
    Ok(depth(
        minimum(prefix.color_bits(), false)?,
        minimum(prefix.alpha_bits(), true)?,
    ))
}

// Substitute only the first-IFD header field. All data and TIFF-relative
// offsets stay in the original source, including the ranges used by zenjpeg.
struct SelectedIfd<'a> {
    inner: std::io::Cursor<&'a [u8]>,
    first_ifd: Option<&'a [u8]>,
}

impl std::io::Read for SelectedIfd<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let position = self.inner.position() as usize;
        let read = self.inner.read(out)?;
        if let Some(field) = self.first_ifd {
            let start = field.len();
            let from = start.max(position);
            let to = (start + field.len()).min(position + read);
            if from < to {
                out[from - position..to - position]
                    .copy_from_slice(&field[from - start..to - start]);
            }
        }
        Ok(read)
    }
}

impl std::io::Seek for SelectedIfd<'_> {
    fn seek(&mut self, position: std::io::SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(position)
    }
}

/// What the guarded decode returns: info, samples, plane count, ColorMap and
/// the YCbCr conversion to apply.
type Decoded = (
    TiffInfo,
    tiff::decoder::DecodingResult,
    usize,
    Option<Vec<u16>>,
    Option<YCbCrToRgb>,
    PixelFormat,
);

/// YCbCr to RGB conversion of TIFF 6.0 section 21, as libtiff's RGBA
/// interface does it. image-tiff returns YCbCr samples as stored (JPEG
/// included: it decodes without color conversion), so the RGB output
/// descriptor is only right after this step.
#[derive(Clone, Copy, Debug)]
struct YCbCrToRgb {
    /// YCbCrCoefficients: luma weights of red, green and blue.
    luma: [f64; 3],
    /// ReferenceBlackWhite: black and white code values of Y, Cb and Cr.
    reference: [f64; 6],
    bits: u8,
}

impl YCbCrToRgb {
    fn from_tags<R: std::io::Read + std::io::Seek>(
        decoder: &mut tiff::decoder::Decoder<R>,
        bits: u8,
    ) -> Result<Self> {
        let max = f64::from((1u32 << bits.min(16)) - 1);
        let mid = f64::from(1u32 << (bits.min(16) - 1));
        let luma = rationals(decoder, 529)?
            .and_then(|v| <[f64; 3]>::try_from(v).ok())
            .unwrap_or([0.299, 0.587, 0.114]);
        let reference = rationals(decoder, 532)?
            .and_then(|v| <[f64; 6]>::try_from(v).ok())
            .unwrap_or([0.0, max, mid, max, mid, max]);
        if luma[1] == 0.0 {
            return Err(at!(TiffError::Decode(
                "YCbCrCoefficients has a zero green weight".into()
            )));
        }
        Ok(Self {
            luma,
            reference,
            bits,
        })
    }

    fn convert(&self, result: &mut tiff::decoder::DecodingResult, cancel: &dyn Stop) -> Result<()> {
        use tiff::decoder::DecodingResult as DR;
        match result {
            DR::U8(buf) if self.bits <= 8 => {
                for (i, px) in buf.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    if i % 8192 == 0 {
                        cancel.check().map_err(|e| at!(TiffError::from(e)))?;
                    }
                    let rgb = self.pixel(px.map(f64::from), 255.0);
                    *px = rgb.map(|v| v as u8);
                }
            }
            DR::U16(buf) if self.bits <= 16 => {
                for (i, px) in buf.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    if i % 8192 == 0 {
                        cancel.check().map_err(|e| at!(TiffError::from(e)))?;
                    }
                    let rgb = self.pixel(px.map(f64::from), 65535.0);
                    *px = rgb.map(|v| v as u16);
                }
            }
            _ => {
                return Err(at!(TiffError::UnsupportedFeature(format!(
                    "{}-bit YCbCr",
                    self.bits
                ))));
            }
        }
        Ok(())
    }

    /// One pixel: code values to Y, Cb, Cr through ReferenceBlackWhite, then
    /// to RGB with the luma weights, rounded and clamped to `max`.
    fn pixel(&self, [y, cb, cr]: [f64; 3], max: f64) -> [f64; 3] {
        let [lr, lg, lb] = self.luma;
        let r = &self.reference;
        let full = |c: f64, black: f64, white: f64, range: f64| {
            let span = if white == black { 1.0 } else { white - black };
            (c - black) * range / span
        };
        // The chroma range is half the luma range, as in libtiff's Code2V.
        let half = (max - 1.0) / 2.0;
        let y = full(y, r[0], r[1], max);
        let cb = full(cb, r[2], r[3], half);
        let cr = full(cr, r[4], r[5], half);
        let red = y + cr * (2.0 - 2.0 * lr);
        let blue = y + cb * (2.0 - 2.0 * lb);
        let green = (y - lb * blue - lr * red) / lg;
        [red, green, blue].map(|v| v.round().clamp(0.0, max))
    }
}

/// A RATIONAL (or integer/float) array tag as `f64`s; `None` when absent.
fn rationals<R: std::io::Read + std::io::Seek>(
    decoder: &mut tiff::decoder::Decoder<R>,
    tag: u16,
) -> Result<Option<Vec<f64>>> {
    use tiff::decoder::ifd::Value;
    fn one(v: &Value) -> Option<f64> {
        Some(match *v {
            Value::Rational(n, d) if d != 0 => f64::from(n) / f64::from(d),
            Value::SRational(n, d) if d != 0 => f64::from(n) / f64::from(d),
            Value::Short(v) => f64::from(v),
            Value::Unsigned(v) => f64::from(v),
            Value::Float(v) => f64::from(v),
            Value::Double(v) => v,
            _ => return None,
        })
    }
    let value = decoder
        .find_tag(Tag::Unknown(tag))
        .map_err(|e| at!(TiffError::from_tiff(e)))?;
    Ok(value.and_then(|v| match &v {
        Value::List(items) => items.iter().map(one).collect(),
        single => one(single).map(|x| vec![x]),
    }))
}

/// Determine float/signed flags from the DecodingResult variant.
fn result_format_flags(result: &tiff::decoder::DecodingResult) -> (bool, bool) {
    use tiff::decoder::DecodingResult as DR;
    match result {
        DR::F16(_) | DR::F32(_) | DR::F64(_) => (true, false),
        DR::I8(_) | DR::I16(_) | DR::I32(_) | DR::I64(_) => (false, true),
        _ => (false, false),
    }
}

/// Fixed per-decode scratch (image-tiff decoder state, predictor rows, strip
/// staging) added on top of the per-pixel peak. The measured intercept was
/// ~350 KiB (benchmarks/tiff_decode_mem_2026-06-23.tsv); 512 KiB is a small
/// defensive round-up. Kept well under 1 MiB so a tiny image still decodes under
/// a 1 MiB cap (the fixed cost must not, on its own, exhaust a sane budget).
const DECODE_SCRATCH_BYTES: u64 = 1 << 19;

/// Keep the existing conservative two-buffer budget for wide samples
/// and conversions. Planar reads and orientation baking also need two
/// buffers, even on the direct 8-bit path.
fn decode_peak_factor(ct: TiffColorType) -> u64 {
    use self::TiffColorType::{Gray, GrayA, RGB, RGBA};
    match ct {
        Gray(8) | GrayA(8) | RGB(8) | RGBA(8) => 1,
        _ => 2,
    }
}

fn output_bytes_per_pixel(ct: TiffColorType) -> usize {
    let channels = match ct {
        TiffColorType::CMYKA(_) => 5,   // count all source inks and alpha
        TiffColorType::Palette(_) => 3, // expanded to RGB
        TiffColorType::Multiband { num_samples: 2, .. } => 2, // GrayAlpha
        _ => ct.num_samples() as usize,
    };
    let bytes_per_channel = match ct.bit_depth() {
        1..=8 => 1,
        9..=16 => 2,
        17..=32 => 4,
        _ => 8,
    };
    channels * bytes_per_channel
}

/// The decoded layout has known channel roles, but TIFF need not declare a
/// transfer function. Keep the previous BT.709 fallback for RGB; source tags
/// remain available in TiffInfo.
pub(crate) const fn pixel_spec(order: ChannelOrder, sample: SampleType) -> PixelFormat {
    let alpha = if order.has_alpha_slot() {
        AlphaMode::Straight
    } else {
        AlphaMode::None
    };
    let color = if order.is_cmyk_family() {
        ColorSpace::cmyk(false, alpha, None)
    } else if order.is_gray_family() {
        ColorSpace::gray(Transfer::Unknown, SignalRange::Full, alpha, None)
    } else {
        ColorSpace::rgb(
            Primaries::Bt709,
            Transfer::Unknown,
            SignalRange::Full,
            alpha,
            None,
        )
    };
    PixelFormat::new_const(SampleLayout::new(sample, order), color)
}

/// Determine storage only after validating the physical channel roles.
/// A signed partial word would require sign extension, which the unpacker
/// does not perform.
fn descriptor_for(
    ct: TiffColorType,
    float: bool,
    signed: bool,
    native: bool,
) -> Result<PixelFormat> {
    use TiffColorType::*;
    let bits = ct.bit_depth();
    let unsupported = || {
        at!(TiffError::UnsupportedFeature(alloc::format!(
            "unsupported TIFF samples for {ct:?} (float={float}, signed={signed}, native={native})"
        )))
    };
    let sample = match (bits, float, signed) {
        (16, true, false) => SampleType::F16,
        (32, true, false) => SampleType::F32,
        (64, true, false) => SampleType::F64,
        (8, false, true) => SampleType::I8,
        (16, false, true) => SampleType::I16,
        (32, false, true) => SampleType::I32,
        (64, false, true) => SampleType::I64,
        (1..=8, false, false) => SampleType::U8,
        (9..=16, false, false) => SampleType::U16,
        (17..=32, false, false) => SampleType::U32,
        (64, false, false) => SampleType::U64,
        _ => return Err(unsupported()),
    };
    let order = match ct {
        Gray(_) => ChannelOrder::Gray,
        GrayA(_) | Multiband { num_samples: 2, .. } => ChannelOrder::GrayAlpha,
        RGB(_) => ChannelOrder::Rgb,
        RGBA(_) => ChannelOrder::Rgba,
        CMYK(_) if native => ChannelOrder::Cmyk,
        CMYKA(_) if native => ChannelOrder::Cmyka,
        CMYK(_) | CMYKA(_) => {
            let display = match sample {
                SampleType::I8 | SampleType::U8 if bits == 8 => SampleType::U8,
                SampleType::U16 if bits == 16 => SampleType::U16,
                SampleType::F32 => SampleType::F32,
                _ => return Err(unsupported()),
            };
            return Ok(pixel_spec(ChannelOrder::Rgba, display));
        }
        Palette(1..=16) if !native && !float && !signed => {
            return Ok(pixel_spec(ChannelOrder::Rgb, SampleType::U8));
        }
        YCbCr(8..=16) if !native && !float && !signed => ChannelOrder::Rgb,
        _ => return Err(unsupported()),
    };
    Ok(pixel_spec(order, sample))
}

pub(crate) fn descriptor_for_info(info: &TiffInfo, native: bool) -> Result<PixelFormat> {
    use TiffColorType::*;
    let ct = info.color_type;
    let bits = info.bit_depth;
    let extras = info.extra_samples();
    let unsupported = || {
        at!(TiffError::UnsupportedFeature(alloc::format!(
            "TIFF {ct:?} with {} samples and ExtraSamples {extras:?}",
            info.channels
        )))
    };
    if !cfg!(feature = "_palette") && matches!(ct, Palette(_)) {
        return Err(at!(TiffError::UnsupportedFeature(
            "palette TIFF decoding requires the `_palette` feature".into()
        )));
    }
    // WhiteIsZero and SGILog are transformed inside the backend.
    if native && matches!(info.photometric, Some(0 | 32844 | 32845)) {
        return Err(at!(TiffError::UnsupportedFeature(
            "photometric conversion required".into()
        )));
    }
    if info.other_inks {
        return Err(at!(TiffError::UnsupportedFeature(
            "non-CMYK separations".into()
        )));
    }
    // The display path accepts one unspecified fourth RGB sample. The
    // backend has already omitted that slot in the chunky RGB readout.
    let padding = !native && matches!(ct, RGB(_)) && info.channels == 4 && extras == [0];
    if !padding && info.channels != ct.num_samples() {
        return Err(unsupported());
    }
    match (ct, extras) {
        (CMYKA(_), [1]) if !native => {
            return Err(at!(TiffError::UnsupportedFeature(
                "CMYK with associated (premultiplied) alpha".into()
            )));
        }
        (RGBA(_) | GrayA(_) | CMYKA(_) | Multiband { num_samples: 2, .. }, [1 | 2]) => {}
        (Multiband { .. }, _) => return Err(unsupported()),
        (RGBA(_) | GrayA(_) | CMYKA(_), []) if native => return Err(unsupported()),
        (_, []) => {}
        (_, [0]) if padding => {}
        _ => return Err(unsupported()),
    }
    let mut spec = descriptor_for(ct, info.is_float, info.is_signed, native)?;
    // The calibrated YCbCr conversion scales to the full output range.
    // Chunky 12-bit JPEG instead yields right-aligned RGB codes directly.
    let scaled = matches!(ct, Palette(_))
        || (bits < 8 && !native)
        || (matches!(ct, YCbCr(_)) && !info.jpeg_rgb);
    if !scaled && bits < spec.layout().sample().bits() {
        let layout = spec
            .layout()
            .try_with_packing(BitPacking::lsb(bits).ok_or_else(unsupported)?)
            .map_err(|_| unsupported())?;
        spec = PixelFormat::new(layout, spec.color().clone()).map_err(|_| unsupported())?;
    }
    if extras == [1] {
        spec = spec
            .with_alpha(AlphaMode::Premultiplied)
            .map_err(|_| unsupported())?;
    }
    descriptor_with_icc(spec, ct, info.icc_profile.as_deref())
}

fn descriptor_with_icc(
    spec: PixelFormat,
    color_type: TiffColorType,
    icc: Option<&[u8]>,
) -> Result<PixelFormat> {
    let Some(icc) = icc else { return Ok(spec) };
    let layout = spec.layout();
    let compatible = match icc_color_space(icc) {
        Some(IccColorSpace::Cmyk) => layout.order().is_cmyk_family(),
        Some(IccColorSpace::Gray) => layout.order().is_gray_family(),
        Some(IccColorSpace::Rgb) => {
            layout.order().is_rgb_family()
                && !matches!(color_type, TiffColorType::CMYK(_) | TiffColorType::CMYKA(_))
        }
        _ => false,
    };
    if !compatible {
        return Ok(spec);
    }
    let color = ColorSpace::from_icc(
        Arc::from(icc),
        spec.color().alpha(),
        RenderingIntent::RelativeColorimetric,
    )
    .map_err(|err| {
        at!(TiffError::Buffer(zenpixels::BufferError::InvalidFormat(
            *err.error()
        )))
    })?;
    PixelFormat::new(layout, color).map_err(|err| {
        at!(TiffError::Buffer(zenpixels::BufferError::InvalidFormat(
            *err.error()
        )))
    })
}

pub(crate) fn icc_color_space(icc: &[u8]) -> Option<IccColorSpace> {
    let declared = u32::from_be_bytes(icc.get(..4)?.try_into().ok()?) as usize;
    let tags = u32::from_be_bytes(icc.get(128..132)?.try_into().ok()?) as usize;
    if icc.get(36..40)? != b"acsp"
        || declared > icc.len()
        || tags == 0
        || tags.checked_mul(12)?.checked_add(132)? > declared
    {
        return None;
    }
    IccColorSpace::from_icc(icc)
}

/// Convert tiff DecodingResult into a PixelBuf.
#[track_caller]
fn convert_to_pixel_buffer(
    info: &TiffInfo,
    result: tiff::decoder::DecodingResult,
    #[cfg(feature = "_palette")] color_map: Option<&[u16]>,
    #[cfg(not(feature = "_palette"))] _color_map: Option<&[u16]>,
    alloc_pref: AllocPref,
    descriptor: PixelFormat,
    cancel: &dyn Stop,
) -> Result<PixelBuf> {
    let (width, height, color_type) = (info.width, info.height, info.color_type);

    match color_type {
        #[cfg(feature = "_palette")]
        TiffColorType::Palette(bits) => {
            let map = color_map
                .ok_or_else(|| at!(TiffError::Decode("palette image missing color map".into())))?;
            expand_palette(
                (width, height),
                bits,
                result,
                map,
                alloc_pref,
                cancel,
                descriptor,
            )
        }
        TiffColorType::CMYK(_) if !descriptor.layout().order().is_cmyk_family() => {
            convert_cmyk(width, height, result, false, alloc_pref, cancel)
        }
        TiffColorType::CMYKA(_) if !descriptor.layout().order().is_cmyk_family() => {
            convert_cmyk(width, height, result, true, alloc_pref, cancel)
        }
        _ => result_to_buffer(width, height, result, descriptor),
    }
}

fn adopt_samples<T: StorageSample>(
    samples: Vec<T>,
    width: u32,
    height: u32,
    spec: PixelFormat,
) -> Result<PixelBuf> {
    PixelBuf::from_samples(samples, width, height, spec)
        .map_err(|err| err.map_error(TiffError::from))
}

/// Check every byte-padded row before slicing the packed buffer.
fn check_packed_len(packed: &[u8], packed_row_bytes: usize, height: u32) -> Result<()> {
    let needed = packed_row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| at!(TiffError::IntSizeOverflow))?;
    if packed.len() < needed {
        return Err(at!(TiffError::Truncated(format!(
            "packed sub-byte data is {} bytes, {} rows of {} bytes need {}",
            packed.len(),
            height,
            packed_row_bytes,
            needed
        ))));
    }
    Ok(())
}

/// Expand byte-padded TIFF rows, optionally scaling the codes for display.
fn unpack_subbyte(
    packed: &[u8],
    (width, height, num_channels): (u32, u32, u16),
    bits: u8,
    scale: bool,
    alloc_pref: AllocPref,
    cancel: &dyn Stop,
) -> Result<Vec<u8>> {
    let samples_per_row = channel_buf_len(width as usize, num_channels as usize)?;
    let pixel_count = channel_buf_len(samples_per_row, height as usize)?;

    // Scale factor: map max value for this bit depth to 255
    let max_val = (1u16 << bits) - 1;

    let bits_per_row = channel_buf_len(samples_per_row, bits as usize)?;
    let packed_row_bytes = bits_per_row.div_ceil(8);
    check_packed_len(packed, packed_row_bytes, height)?;
    let mut out = vec_with_capacity(alloc_pref, true, pixel_count)?;

    for row in 0..height as usize {
        let row_start = row * packed_row_bytes;
        let row_data = &packed[row_start..row_start + packed_row_bytes];

        let mut bit_offset = 0usize;
        for _ in 0..samples_per_row {
            if out.len() % 16384 == 0 {
                cancel.check().map_err(|e| at!(TiffError::from(e)))?;
            }
            let byte_idx = bit_offset / 8;
            let bit_in_byte = bit_offset % 8;

            // Extract the sample value from the packed bytes (MSB first)
            let raw = if bit_in_byte + bits as usize <= 8 {
                // Fits within a single byte
                let shift = 8 - bit_in_byte - bits as usize;
                (row_data[byte_idx] >> shift) & ((1u8 << bits) - 1)
            } else {
                // Spans two bytes
                let combined = ((row_data[byte_idx] as u16) << 8)
                    | row_data.get(byte_idx + 1).copied().unwrap_or(0) as u16;
                let shift = 16 - bit_in_byte - bits as usize;
                ((combined >> shift) & ((1u16 << bits) - 1)) as u8
            };

            // Scale to 0-255
            let scaled = (raw as u16 * 255).checked_div(max_val).unwrap_or(0) as u8;
            out.push(if scale { scaled } else { raw });

            bit_offset += bits as usize;
        }
    }

    Ok(out)
}

/// Interleave planar image data (RRRGGGBBB → RGBRGBRGB).
///
/// The tiff crate's `read_image_to_buffer` stores planes consecutively in memory.
/// This function interleaves them into standard pixel-interleaved layout.
#[track_caller]
fn interleave_planes(
    result: tiff::decoder::DecodingResult,
    width: u32,
    height: u32,
    num_planes: usize,
    color: TiffColorType,
    pref: AllocPref,
    cancel: &dyn Stop,
) -> Result<tiff::decoder::DecodingResult> {
    use tiff::decoder::DecodingResult as DR;
    if num_planes != usize::from(color.num_samples()) {
        return Err(at!(TiffError::UnsupportedFeature(
            "unrepresented TIFF planes".into()
        )));
    }
    let pixels = channel_buf_len(width as usize, height as usize)?;
    let total = channel_buf_len(pixels, num_planes)?;
    fn weave<T: Copy>(
        data: Vec<T>,
        pixels: usize,
        total: usize,
        pref: AllocPref,
        cancel: &dyn Stop,
    ) -> Result<Vec<T>> {
        if data.len() != total || pixels == 0 {
            return Err(at!(TiffError::Decode(
                "inconsistent TIFF plane lengths".into()
            )));
        }
        let mut out = vec_with_capacity(pref, true, total)?;
        for i in 0..pixels {
            if i % 8192 == 0 {
                cancel.check().map_err(|e| at!(TiffError::from(e)))?;
            }
            for plane in data.chunks_exact(pixels) {
                out.push(plane[i]);
            }
        }
        Ok(out)
    }
    macro_rules! interleave {
        ($($variant:ident),*) => {
            match result {
                $(DR::$variant(v) => Ok(DR::$variant(weave(v, pixels, total, pref, cancel)?)),)*
            }
        };
    }
    interleave!(U8, U16, U32, U64, I8, I16, I32, I64, F16, F32, F64)
}

fn result_to_buffer(
    width: u32,
    height: u32,
    result: tiff::decoder::DecodingResult,
    descriptor: PixelFormat,
) -> Result<PixelBuf> {
    use tiff::decoder::DecodingResult as DR;
    match result {
        DR::U8(v) => adopt_samples(v, width, height, descriptor),
        DR::U16(v) => adopt_samples(v, width, height, descriptor),
        DR::U32(v) => adopt_samples(v, width, height, descriptor),
        DR::U64(v) => adopt_samples(v, width, height, descriptor),
        DR::I8(v) => adopt_samples(v, width, height, descriptor),
        DR::I16(v) => adopt_samples(v, width, height, descriptor),
        DR::I32(v) => adopt_samples(v, width, height, descriptor),
        DR::I64(v) => adopt_samples(v, width, height, descriptor),
        DR::F32(v) => adopt_samples(v, width, height, descriptor),
        DR::F64(v) => adopt_samples(v, width, height, descriptor),
        DR::F16(v) => {
            // Both half types store one native u16, including NaN payloads.
            let words = bytemuck::allocation::cast_vec(v);
            adopt_samples(
                zenpixels::F16Sample::vec_from_bits(words),
                width,
                height,
                descriptor,
            )
        }
    }
}

/// Compute `pixel_count * dst_ch` with an overflow guard (defensive; the inputs
/// are bounded by an already-allocated buffer, but guard anyway).
fn channel_buf_len(pixel_count: usize, dst_ch: usize) -> Result<usize> {
    pixel_count.checked_mul(dst_ch).ok_or_else(|| {
        at!(TiffError::LimitExceeded(alloc::format!(
            "channel buffer size overflow: {pixel_count} * {dst_ch}"
        )))
    })
}

/// Convert CMYK/CMYKA to RGBA.
#[track_caller]
fn convert_cmyk(
    width: u32,
    height: u32,
    result: tiff::decoder::DecodingResult,
    has_alpha: bool,
    alloc_pref: AllocPref,
    cancel: &dyn Stop,
) -> Result<PixelBuf> {
    use tiff::decoder::DecodingResult as DR;

    match result {
        DR::U8(data) => {
            let src_channels: usize = if has_alpha { 5 } else { 4 };
            let pixel_count = data.len() / src_channels;
            // Full-image RGBA output → fallible default; the 3-mode pref can
            // still force the infallible fast path.
            // Preallocated slice writes, NOT per-element `Vec::push`: push
            // re-checks capacity every element and its possible realloc blocks
            // vectorization, so LLVM cannot widen the stores. `chunks_exact`
            // yields exactly `pixel_count` chunks by construction
            // (`pixel_count == data.len() / src_channels`), so the zip covers
            // the whole output. See benchmarks/channel_expand_2026-08-01.md.
            let mut rgba = vec_zeroed(alloc_pref, true, channel_buf_len(pixel_count, 4)?)?;

            for (i, (px, out)) in data
                .chunks_exact(src_channels)
                .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
                .enumerate()
            {
                if i % 16384 == 0 {
                    cancel.check().map_err(|e| at!(TiffError::from(e)))?;
                }
                let c = px[0] as f32 / 255.0;
                let m = px[1] as f32 / 255.0;
                let y = px[2] as f32 / 255.0;
                let k = px[3] as f32 / 255.0;

                out[0] = ((1.0 - c) * (1.0 - k) * 255.0 + 0.5) as u8;
                out[1] = ((1.0 - m) * (1.0 - k) * 255.0 + 0.5) as u8;
                out[2] = ((1.0 - y) * (1.0 - k) * 255.0 + 0.5) as u8;
                out[3] = if has_alpha { px[4] } else { 255 };
            }

            let desc = pixel_spec(ChannelOrder::Rgba, SampleType::U8);
            adopt_samples(rgba, width, height, desc)
        }
        DR::I8(data) => {
            // Signed CMYK: offset to unsigned first, then convert
            let src_channels: usize = if has_alpha { 5 } else { 4 };
            let pixel_count = data.len() / src_channels;
            // Slice writes — see the U8 arm above for why.
            let mut rgba = vec_zeroed(alloc_pref, true, channel_buf_len(pixel_count, 4)?)?;

            for (i, (px, out)) in data
                .chunks_exact(src_channels)
                .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
                .enumerate()
            {
                if i % 16384 == 0 {
                    cancel.check().map_err(|e| at!(TiffError::from(e)))?;
                }
                let c = px[0].wrapping_add(i8::MIN) as u8 as f32 / 255.0;
                let m = px[1].wrapping_add(i8::MIN) as u8 as f32 / 255.0;
                let y = px[2].wrapping_add(i8::MIN) as u8 as f32 / 255.0;
                let k = px[3].wrapping_add(i8::MIN) as u8 as f32 / 255.0;

                out[0] = ((1.0 - c) * (1.0 - k) * 255.0 + 0.5) as u8;
                out[1] = ((1.0 - m) * (1.0 - k) * 255.0 + 0.5) as u8;
                out[2] = ((1.0 - y) * (1.0 - k) * 255.0 + 0.5) as u8;
                out[3] = if has_alpha {
                    px[4].wrapping_add(i8::MIN) as u8
                } else {
                    255
                };
            }

            let desc = pixel_spec(ChannelOrder::Rgba, SampleType::U8);
            adopt_samples(rgba, width, height, desc)
        }
        DR::U16(data) => {
            let src_channels: usize = if has_alpha { 5 } else { 4 };
            let pixel_count = data.len() / src_channels;
            // Slice writes — see the U8 arm above for why.
            let mut rgba: Vec<u16> =
                vec_zeroed(alloc_pref, true, channel_buf_len(pixel_count, 4)?)?;

            let max = u16::MAX as f64;
            for (i, (px, out)) in data
                .chunks_exact(src_channels)
                .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
                .enumerate()
            {
                if i % 16384 == 0 {
                    cancel.check().map_err(|e| at!(TiffError::from(e)))?;
                }
                let c = px[0] as f64 / max;
                let m = px[1] as f64 / max;
                let y = px[2] as f64 / max;
                let k = px[3] as f64 / max;

                out[0] = ((1.0 - c) * (1.0 - k) * max + 0.5) as u16;
                out[1] = ((1.0 - m) * (1.0 - k) * max + 0.5) as u16;
                out[2] = ((1.0 - y) * (1.0 - k) * max + 0.5) as u16;
                out[3] = if has_alpha { px[4] } else { u16::MAX };
            }

            let desc = pixel_spec(ChannelOrder::Rgba, SampleType::U16);
            adopt_samples(rgba, width, height, desc)
        }
        DR::F32(data) => {
            let src_channels: usize = if has_alpha { 5 } else { 4 };
            let pixel_count = data.len() / src_channels;
            // Slice writes — see the U8 arm above for why.
            let mut rgba: Vec<f32> =
                vec_zeroed(alloc_pref, true, channel_buf_len(pixel_count, 4)?)?;

            for (i, (px, out)) in data
                .chunks_exact(src_channels)
                .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
                .enumerate()
            {
                if i % 16384 == 0 {
                    cancel.check().map_err(|e| at!(TiffError::from(e)))?;
                }
                let c = px[0];
                let m = px[1];
                let y = px[2];
                let k = px[3];

                out[0] = (1.0 - c) * (1.0 - k);
                out[1] = (1.0 - m) * (1.0 - k);
                out[2] = (1.0 - y) * (1.0 - k);
                out[3] = if has_alpha { px[4] } else { 1.0 };
            }

            let desc = pixel_spec(ChannelOrder::Rgba, SampleType::F32);
            adopt_samples(rgba, width, height, desc)
        }
        _ => Err(at!(TiffError::UnsupportedFeature(
            "unsupported sample type for CMYK conversion".into(),
        ))),
    }
}

/// Expand palette indices to RGB using the TIFF color map.
///
/// The color map has 3 × 2^bits entries as u16 values, laid out as
/// [R0..Rn, G0..Gn, B0..Bn]. Each entry is scaled from u16 to u8 (>> 8).
#[cfg(feature = "_palette")]
#[track_caller]
fn expand_palette(
    (width, height): (u32, u32),
    bits: u8,
    result: tiff::decoder::DecodingResult,
    color_map: &[u16],
    alloc_pref: AllocPref,
    cancel: &dyn Stop,
    descriptor: PixelFormat,
) -> Result<PixelBuf> {
    use tiff::decoder::DecodingResult as DR;

    let num_entries = 1usize << bits;
    if color_map.len() < num_entries * 3 {
        return Err(at!(TiffError::Decode(alloc::format!(
            "palette color map too short: {} entries, expected {}",
            color_map.len(),
            num_entries * 3
        ))));
    }

    let pixel_count = channel_buf_len(width as usize, height as usize)?;
    // Keep indices in their original storage. A usize per pixel would
    // exceed the two-buffer display budget even for an 8-bit palette.
    let indices = match (bits, result) {
        (1..=7, DR::U8(packed)) => DR::U8(unpack_palette_indices(
            &packed, width, height, bits, alloc_pref, cancel,
        )?),
        (8, v @ DR::U8(_)) | (9..=16, v @ DR::U16(_)) => v,
        _ => {
            return Err(at!(TiffError::UnsupportedFeature(
                "palette sample format".into()
            )));
        }
    };
    let mut rgb = vec_zeroed(alloc_pref, true, channel_buf_len(pixel_count, 3)?)?;
    for (i, out) in rgb.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        if i % 16384 == 0 {
            cancel.check().map_err(|e| at!(TiffError::from(e)))?;
        }
        let idx = match &indices {
            DR::U8(v) => v.get(i).copied().map(usize::from),
            DR::U16(v) => v.get(i).copied().map(usize::from),
            _ => None,
        }
        .filter(|&idx| idx < num_entries)
        .ok_or_else(|| at!(TiffError::Decode("missing or invalid palette index".into())))?;
        for (channel, byte) in out.iter_mut().enumerate() {
            *byte = (color_map[channel * num_entries + idx] >> 8) as u8;
        }
    }
    adopt_samples(rgb, width, height, descriptor)
}

#[cfg(feature = "_palette")]
fn unpack_palette_indices(
    packed: &[u8],
    width: u32,
    height: u32,
    bits: u8,
    pref: AllocPref,
    cancel: &dyn Stop,
) -> Result<Vec<u8>> {
    unpack_subbyte(packed, (width, height, 1), bits, false, pref, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_checks_match_whole_buffer_including_late_color_and_alpha() {
        use enough::{StopReason, Unstoppable};
        use zenpixels::sample::ExactDepth;
        struct Timeout;
        impl Stop for Timeout {
            fn check(&self) -> core::result::Result<(), StopReason> {
                Err(StopReason::TimedOut)
            }
        }
        for (width, height) in [(257, 513), (131073, 1)] {
            for last in [[0u16, 65535], [16, 65535], [65535, 32768], [1, 2]] {
                let mut words = [64u16, 65535].repeat((width * height) as usize);
                let end = words.len();
                words[end - 2..].copy_from_slice(&last);
                let format = pixel_spec(ChannelOrder::GrayAlpha, SampleType::U16);
                let pixels = PixelBuf::from_bytes(
                    bytemuck::cast_slice(&words).to_vec(),
                    width,
                    height,
                    format,
                )
                .unwrap();
                let expected = ExactDepth::measure(&pixels.as_view()).unwrap();
                assert_eq!(
                    measure_depth(&pixels, &Unstoppable).unwrap(),
                    Some(expected)
                );
                assert!(matches!(
                    measure_depth(&pixels, &Timeout).unwrap_err().error(),
                    TiffError::Stopped(StopReason::TimedOut)
                ));
            }
        }
    }

    #[test]
    fn validated_raster_has_its_own_exact_limit() {
        let config = TiffDecodeConfig::default();
        config.validate(10_000, 10_000, 3, 1).unwrap();
        let raster = raster_limits(10_000, 10_000, 3).unwrap();
        assert_eq!(raster.decoding_buffer_size, 300_000_000);
        assert_eq!(derive_tiff_limits(&config).decoding_buffer_size, 256 << 20);
        assert_eq!(
            derive_tiff_limits(&config).intermediate_buffer_size,
            128 << 20
        );
        assert!(
            config
                .with_max_memory(300_000_000 + DECODE_SCRATCH_BYTES - 1)
                .validate(10_000, 10_000, 3, 1)
                .is_err()
        );
        assert!(raster_limits(u32::MAX, u32::MAX, 8).is_err());
    }

    #[test]
    fn default_config_has_limits() {
        let config = TiffDecodeConfig::default();
        assert_eq!(config.max_pixels, Some(120_000_000));
        assert_eq!(config.max_memory_bytes, Some(4 * 1024 * 1024 * 1024));
    }

    #[test]
    fn none_config_has_no_limits() {
        let config = TiffDecodeConfig::none();
        assert!(config.max_pixels.is_none());
        assert!(config.max_memory_bytes.is_none());
    }

    #[test]
    fn builder_sets_max_pixels() {
        let config = TiffDecodeConfig::none().with_max_pixels(5_000);
        assert_eq!(config.max_pixels, Some(5_000));
    }

    #[test]
    fn builder_sets_max_memory() {
        let config = TiffDecodeConfig::none().with_max_memory(20_000);
        assert_eq!(config.max_memory_bytes, Some(20_000));
    }

    #[test]
    fn descriptor_for_gray8() {
        let d = descriptor_for(TiffColorType::Gray(8), false, false, false).unwrap();
        assert_eq!(d.layout().sample(), SampleType::U8);
        assert_eq!(d.layout().order(), ChannelOrder::Gray);
    }

    #[test]
    fn descriptor_for_rgb16() {
        let d = descriptor_for(TiffColorType::RGB(16), false, false, false).unwrap();
        assert_eq!(d.layout().sample(), SampleType::U16);
        assert_eq!(d.layout().order(), ChannelOrder::Rgb);
    }

    #[test]
    fn descriptor_for_rgba_float() {
        let d = descriptor_for(TiffColorType::RGBA(32), true, false, false).unwrap();
        assert_eq!(d.layout().sample(), SampleType::F32);
        assert_eq!(d.layout().order(), ChannelOrder::Rgba);
    }

    #[test]
    fn descriptor_for_cmyk() {
        let d = descriptor_for(TiffColorType::CMYK(8), false, false, false).unwrap();
        assert_eq!(d.layout().order(), ChannelOrder::Rgba);
    }

    #[test]
    fn descriptor_for_palette() {
        let d = descriptor_for(TiffColorType::Palette(8), false, false, false).unwrap();
        assert_eq!(d, pixel_spec(ChannelOrder::Rgb, SampleType::U8));
    }

    #[test]
    fn descriptor_for_multiband_2ch() {
        let d = descriptor_for(
            TiffColorType::Multiband {
                bit_depth: 8,
                num_samples: 2,
            },
            false,
            false,
            false,
        )
        .unwrap();
        assert_eq!(d.layout().order(), ChannelOrder::GrayAlpha);
        assert_eq!(d.layout().sample(), SampleType::U8);
    }

    /// Untrusted dims against a short packed buffer must error, not panic
    /// (zenextras#3): 3 rows of 1-bit 8-px data need 3 bytes; give 2.
    #[test]
    fn unpack_subbyte_short_buffer_errors_instead_of_panicking() {
        let packed = [0b1010_1010u8, 0b0101_0101];
        let r = std::panic::catch_unwind(|| {
            unpack_subbyte(
                &packed,
                (8, 3, 1),
                1,
                true,
                AllocPref::CodecDefault,
                &enough::Unstoppable,
            )
        });
        let r = r.expect("must not panic on a short buffer");
        assert!(
            matches!(
                r.as_ref().map_err(|e| e.error()),
                Err(TiffError::Truncated(_))
            ),
            "{r:?}"
        );
    }

    #[cfg(feature = "_palette")]
    #[test]
    fn unpack_palette_indices_short_buffer_errors_instead_of_panicking() {
        let packed = [0xF0u8];
        let r = std::panic::catch_unwind(|| {
            unpack_palette_indices(
                &packed,
                4,
                2,
                4,
                AllocPref::CodecDefault,
                &enough::Unstoppable,
            )
        });
        let r = r.expect("must not panic on a short buffer");
        assert!(
            matches!(
                r.as_ref().map_err(|e| e.error()),
                Err(TiffError::Truncated(_))
            ),
            "{r:?}"
        );
    }

    #[test]
    fn unpack_1bit() {
        // 8 pixels wide, 1 row, 1-bit: packed = [0b10110100] = 1,0,1,1,0,1,0,0
        let packed = vec![0b1011_0100];
        let result = unpack_subbyte(
            &packed,
            (8, 1, 1),
            1,
            true,
            AllocPref::CodecDefault,
            &enough::Unstoppable,
        )
        .unwrap();
        assert_eq!(result, vec![255, 0, 255, 255, 0, 255, 0, 0]);
    }

    #[test]
    fn unpack_2bit() {
        // 4 pixels wide, 1 row, 2-bit: packed = [0b11_10_01_00]
        let packed = vec![0b11_10_01_00];
        let result = unpack_subbyte(
            &packed,
            (4, 1, 1),
            2,
            true,
            AllocPref::CodecDefault,
            &enough::Unstoppable,
        )
        .unwrap();
        assert_eq!(result, vec![255, 170, 85, 0]);
    }

    #[test]
    fn unpack_4bit() {
        // 2 pixels wide, 1 row, 4-bit: packed = [0xF0]
        let packed = vec![0xF0];
        let result = unpack_subbyte(
            &packed,
            (2, 1, 1),
            4,
            true,
            AllocPref::CodecDefault,
            &enough::Unstoppable,
        )
        .unwrap();
        assert_eq!(result, vec![255, 0]);
    }

    #[test]
    fn decode_peak_factor_one_for_8bit_interleaved() {
        use self::TiffColorType::{Gray, GrayA, RGB, RGBA};
        // image-tiff's U8 buffer is moved into the output — measured ~1× (2026-06-23).
        for ct in [Gray(8), GrayA(8), RGB(8), RGBA(8)] {
            assert_eq!(decode_peak_factor(ct), 1, "{ct:?} should move (1x)");
        }
    }

    #[test]
    fn decode_peak_factor_two_for_conversions() {
        use self::TiffColorType::{CMYK, Gray, RGB};
        // CMYK→RGBA, 16-bit widening, sub-byte unpack hold source + dest — measured ~2×.
        for ct in [CMYK(8), RGB(16), Gray(16), Gray(1)] {
            assert_eq!(decode_peak_factor(ct), 2, "{ct:?} should convert (2x)");
        }
    }

    #[test]
    fn validate_rejects_conversion_overshoot_passed_by_direct() {
        // 1000×1000 RGBA8 output = 4 MiB, cap = 6 MiB. The direct (1×) path fits
        // (4 + 0.5 MiB scratch < 6); the 2× conversion path must be rejected
        // (8 + 0.5 > 6) — exactly the case the old output-only guard accepted.
        let (w, h, bpp) = (1000u32, 1000u32, 4u32);
        let cfg = TiffDecodeConfig::none().with_max_memory(6 * 1024 * 1024);
        assert!(
            cfg.validate(w, h, bpp, 1).is_ok(),
            "direct 1x path should pass"
        );
        assert!(
            cfg.validate(w, h, bpp, 2).is_err(),
            "conversion 2x path must be rejected"
        );
    }
}
