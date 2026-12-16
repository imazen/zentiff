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
    AlphaMode, ChannelOrder, ColorOrigin, ColorSpace, IccColorSpace, PixelBuf, PixelFormat,
    Primaries, RenderingIntent, SampleLayout, SampleType, SignalRange, Transfer, TypedElement,
};

use crate::alloc_util::{AllocPref, vec_with_capacity, vec_zeroed};

use crate::error::{Result, TiffError};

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

/// TIFF image metadata from decoding.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct TiffInfo {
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
        }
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
/// should never need to exceed the whole-image memory budget, so capping both
/// at `max_memory_bytes` bounds the per-segment allocations without rejecting
/// any image that already fits under the pixel/memory cap.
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
    // of the two, so no allocation grows. IFD0's own tags are parsed by
    // `Decoder::new` before `with_limits` and keep image-tiff's defaults.
    limits.ifd_value_size = limits.decoding_buffer_size;
    limits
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
) -> Option<Vec<u8>> {
    match decoder.get_tag_u8_vec(tag) {
        Ok(v) if !v.is_empty() => Some(v),
        _ => None,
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
) {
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
        if !decoder.more_images() || decoder.next_image().is_err() {
            break;
        }
    }
    info.page_count = Some(count);
    if !inspect_supplements {
        info.primary_pages = count;
    }
    let _ = decoder.seek_to_image(0);
}

/// IFD0 descriptive (0th-IFD) tags re-folded into the re-extracted EXIF blob.
///
/// On encode, zentiff *decomposes* an EXIF blob: descriptive IFD0 tags (camera
/// identity, dates, rights, free-text) are routed to the output TIFF's IFD0, the
/// real EXIF tags to the EXIF sub-IFD (34665), and GPS to the GPS sub-IFD. To
/// surface those IFD0 descriptive tags again in the re-extracted blob (so a
/// round-trip is faithful), decode reads them back from IFD0 and merges them with
/// the EXIF sub-IFD tags. Mirrors `encode::is_ifd0_descriptive_tag`.
const IFD0_DESCRIPTIVE_TAGS: &[Tag] = &[
    Tag::Unknown(0x010D), // DocumentName
    Tag::ImageDescription,
    Tag::Make,
    Tag::Model,
    Tag::Software,
    Tag::DateTime,
    Tag::Artist,
    Tag::HostComputer,
    Tag::Copyright,
];

/// Extract the EXIF metadata as a standalone TIFF byte blob.
///
/// TIFF stores EXIF as a pointer to a sub-IFD (Tag 34665) plus descriptive tags
/// in IFD0. We gather both — the IFD0 descriptive tags and the EXIF sub-IFD's
/// tags — and re-serialize them as a standalone TIFF blob downstream consumers
/// (e.g., image-rs, kamadak-exif) can parse. Returns `None` if neither is present.
fn read_exif_bytes<R: std::io::Read + std::io::Seek>(
    decoder: &mut tiff::decoder::Decoder<R>,
) -> Option<Vec<u8>> {
    // IFD0 descriptive tags (read from the current/main directory).
    let mut entries: Vec<(Tag, Value)> = Vec::new();
    for &tag in IFD0_DESCRIPTIVE_TAGS {
        if let Ok(Some(v)) = decoder.find_tag(tag) {
            entries.push((tag, v));
        }
    }

    // EXIF sub-IFD tags (follow the 34665 pointer, if present).
    if let Ok(Some(ptr_val)) = decoder.find_tag(Tag::ExifDirectory)
        && let Ok(ptr) = ptr_val.into_ifd_pointer()
        && let Ok(dir) = decoder.read_directory(ptr)
    {
        let ifd_dec = decoder.read_directory_tags(&dir);
        for (tag, value) in ifd_dec.tag_iter().filter_map(|r| r.ok()) {
            entries.push((tag, value));
        }
    }

    if entries.is_empty() {
        return None;
    }
    // TIFF requires ascending tag order within an IFD.
    entries.sort_by_key(|(tag, _)| tag.to_u16());
    serialize_exif_ifd(decoder, entries)
}

/// Serialize a list of EXIF/TIFF tag entries into a standalone TIFF byte blob.
///
/// Format: TIFF header (8 bytes) + IFD entry count (2 bytes) + entries
/// (12 bytes each) + next IFD offset (4 bytes) + data.
fn serialize_exif_ifd<R: std::io::Read + std::io::Seek>(
    decoder: &mut tiff::decoder::Decoder<R>,
    entries: Vec<(Tag, Value)>,
) -> Option<Vec<u8>> {
    let byte_order = decoder.byte_order();
    let is_le = matches!(byte_order, tiff::tags::ByteOrder::LittleEndian);

    // Helper closures for writing endian-aware values
    let write_u16 = |buf: &mut Vec<u8>, val: u16| {
        if is_le {
            buf.extend_from_slice(&val.to_le_bytes());
        } else {
            buf.extend_from_slice(&val.to_be_bytes());
        }
    };
    let write_u32 = |buf: &mut Vec<u8>, val: u32| {
        if is_le {
            buf.extend_from_slice(&val.to_le_bytes());
        } else {
            buf.extend_from_slice(&val.to_be_bytes());
        }
    };

    let mut buf = Vec::new();

    // TIFF header
    if is_le {
        buf.extend_from_slice(b"II"); // Little-endian
    } else {
        buf.extend_from_slice(b"MM"); // Big-endian
    }
    write_u16(&mut buf, 42); // TIFF magic
    write_u32(&mut buf, 8); // Offset to first IFD (immediately after header)

    let entry_count = entries.len() as u16;
    write_u16(&mut buf, entry_count);

    // We'll write 12 bytes per entry, then 4 bytes for next-IFD (0).
    // Data that doesn't fit in 4 bytes goes after the IFD.
    let ifd_end = 8 + 2 + (entry_count as u32) * 12 + 4;
    let mut overflow_data: Vec<u8> = Vec::new();

    for (tag, value) in &entries {
        let tag_id = tag.to_u16();
        write_u16(&mut buf, tag_id);

        // Encode the value, determining type and bytes
        match value {
            Value::Byte(v) => {
                write_u16(&mut buf, 1); // BYTE
                write_u32(&mut buf, 1); // count
                let mut val_bytes = [0u8; 4];
                val_bytes[0] = *v;
                buf.extend_from_slice(&val_bytes);
            }
            Value::Short(v) => {
                write_u16(&mut buf, 3); // SHORT
                write_u32(&mut buf, 1);
                let mut val_bytes = [0u8; 4];
                if is_le {
                    val_bytes[..2].copy_from_slice(&v.to_le_bytes());
                } else {
                    val_bytes[..2].copy_from_slice(&v.to_be_bytes());
                }
                buf.extend_from_slice(&val_bytes);
            }
            Value::Unsigned(v) => {
                write_u16(&mut buf, 4); // LONG
                write_u32(&mut buf, 1);
                write_u32(&mut buf, *v);
            }
            Value::Signed(v) => {
                write_u16(&mut buf, 9); // SLONG
                write_u32(&mut buf, 1);
                if is_le {
                    buf.extend_from_slice(&v.to_le_bytes());
                } else {
                    buf.extend_from_slice(&v.to_be_bytes());
                }
            }
            Value::Rational(n, d) => {
                let offset = ifd_end + overflow_data.len() as u32;
                write_u16(&mut buf, 5); // RATIONAL
                write_u32(&mut buf, 1);
                write_u32(&mut buf, offset);
                if is_le {
                    overflow_data.extend_from_slice(&n.to_le_bytes());
                    overflow_data.extend_from_slice(&d.to_le_bytes());
                } else {
                    overflow_data.extend_from_slice(&n.to_be_bytes());
                    overflow_data.extend_from_slice(&d.to_be_bytes());
                }
            }
            Value::SRational(n, d) => {
                let offset = ifd_end + overflow_data.len() as u32;
                write_u16(&mut buf, 10); // SRATIONAL
                write_u32(&mut buf, 1);
                write_u32(&mut buf, offset);
                if is_le {
                    overflow_data.extend_from_slice(&n.to_le_bytes());
                    overflow_data.extend_from_slice(&d.to_le_bytes());
                } else {
                    overflow_data.extend_from_slice(&n.to_be_bytes());
                    overflow_data.extend_from_slice(&d.to_be_bytes());
                }
            }
            Value::Ascii(s) => {
                let bytes = s.as_bytes();
                // ASCII includes null terminator
                let count = bytes.len() as u32 + 1;
                write_u16(&mut buf, 2); // ASCII
                write_u32(&mut buf, count);
                if count <= 4 {
                    let mut val_bytes = [0u8; 4];
                    val_bytes[..bytes.len()].copy_from_slice(bytes);
                    buf.extend_from_slice(&val_bytes);
                } else {
                    let offset = ifd_end + overflow_data.len() as u32;
                    write_u32(&mut buf, offset);
                    overflow_data.extend_from_slice(bytes);
                    overflow_data.push(0); // null terminator
                }
            }
            Value::List(items) => {
                // Determine homogeneous type from first element
                if let Some(first) = items.first() {
                    let count = items.len() as u32;
                    match first {
                        Value::Byte(_) => {
                            write_u16(&mut buf, 1); // BYTE
                            write_u32(&mut buf, count);
                            if count <= 4 {
                                let mut val_bytes = [0u8; 4];
                                for (i, item) in items.iter().enumerate().take(4) {
                                    if let Value::Byte(b) = item {
                                        val_bytes[i] = *b;
                                    }
                                }
                                buf.extend_from_slice(&val_bytes);
                            } else {
                                let offset = ifd_end + overflow_data.len() as u32;
                                write_u32(&mut buf, offset);
                                for item in items {
                                    if let Value::Byte(b) = item {
                                        overflow_data.push(*b);
                                    }
                                }
                            }
                        }
                        Value::Short(_) => {
                            write_u16(&mut buf, 3); // SHORT
                            write_u32(&mut buf, count);
                            if count <= 2 {
                                let mut val_bytes = [0u8; 4];
                                for (i, item) in items.iter().enumerate().take(2) {
                                    if let Value::Short(v) = item {
                                        let b = if is_le {
                                            v.to_le_bytes()
                                        } else {
                                            v.to_be_bytes()
                                        };
                                        val_bytes[i * 2..i * 2 + 2].copy_from_slice(&b);
                                    }
                                }
                                buf.extend_from_slice(&val_bytes);
                            } else {
                                let offset = ifd_end + overflow_data.len() as u32;
                                write_u32(&mut buf, offset);
                                for item in items {
                                    if let Value::Short(v) = item {
                                        if is_le {
                                            overflow_data.extend_from_slice(&v.to_le_bytes());
                                        } else {
                                            overflow_data.extend_from_slice(&v.to_be_bytes());
                                        }
                                    }
                                }
                            }
                        }
                        Value::Rational(_, _) => {
                            write_u16(&mut buf, 5); // RATIONAL
                            write_u32(&mut buf, count);
                            let offset = ifd_end + overflow_data.len() as u32;
                            write_u32(&mut buf, offset);
                            for item in items {
                                if let Value::Rational(n, d) = item {
                                    if is_le {
                                        overflow_data.extend_from_slice(&n.to_le_bytes());
                                        overflow_data.extend_from_slice(&d.to_le_bytes());
                                    } else {
                                        overflow_data.extend_from_slice(&n.to_be_bytes());
                                        overflow_data.extend_from_slice(&d.to_be_bytes());
                                    }
                                }
                            }
                        }
                        Value::Unsigned(_) => {
                            write_u16(&mut buf, 4); // LONG
                            write_u32(&mut buf, count);
                            if count == 1 {
                                if let Value::Unsigned(v) = items[0] {
                                    write_u32(&mut buf, v);
                                } else {
                                    write_u32(&mut buf, 0);
                                }
                            } else {
                                let offset = ifd_end + overflow_data.len() as u32;
                                write_u32(&mut buf, offset);
                                for item in items {
                                    if let Value::Unsigned(v) = item {
                                        if is_le {
                                            overflow_data.extend_from_slice(&v.to_le_bytes());
                                        } else {
                                            overflow_data.extend_from_slice(&v.to_be_bytes());
                                        }
                                    }
                                }
                            }
                        }
                        // Fallback: skip unknown list element types
                        _ => {
                            write_u16(&mut buf, 7); // UNDEFINED
                            write_u32(&mut buf, 0);
                            write_u32(&mut buf, 0);
                        }
                    }
                } else {
                    // Empty list
                    write_u16(&mut buf, 7); // UNDEFINED
                    write_u32(&mut buf, 0);
                    write_u32(&mut buf, 0);
                }
            }
            // Skip types we don't need to serialize
            _ => {
                write_u16(&mut buf, 7); // UNDEFINED
                write_u32(&mut buf, 0);
                write_u32(&mut buf, 0);
            }
        }
    }

    // Next IFD offset = 0 (no more IFDs)
    write_u32(&mut buf, 0);

    // Append overflow data
    buf.extend_from_slice(&overflow_data);

    if buf.len() > 8 + 2 + 4 {
        // Only return if we have actual content beyond the header
        Some(buf)
    } else {
        None
    }
}

/// Extract all metadata fields from a TIFF decoder into a `TiffInfo`.
///
/// Populates ICC, EXIF, XMP, IPTC, resolution, orientation, compression,
/// photometric, samples-per-pixel, page count, and page name.
fn extract_metadata<R: std::io::Read + std::io::Seek>(
    decoder: &mut tiff::decoder::Decoder<R>,
    info: &mut TiffInfo,
) {
    // Tag constants not defined in the tiff crate
    const TAG_XMP: Tag = Tag::Unknown(700);
    const TAG_IPTC: Tag = Tag::Unknown(33723);
    const TAG_PAGE_NAME: Tag = Tag::Unknown(285);

    // Byte-array metadata
    info.icc_profile = read_bytes_tag(decoder, Tag::IccProfile);
    info.xmp = read_bytes_tag(decoder, TAG_XMP);
    info.iptc = read_bytes_tag(decoder, TAG_IPTC);

    // EXIF sub-IFD
    info.exif = read_exif_bytes(decoder);

    // Resolution
    info.resolution_unit = read_u16_tag(decoder, Tag::ResolutionUnit);
    info.x_resolution = read_rational(decoder, Tag::XResolution);
    info.y_resolution = read_rational(decoder, Tag::YResolution);
    info.dpi = compute_dpi(info.resolution_unit, info.x_resolution, info.y_resolution);

    // Orientation
    info.orientation = read_u16_tag(decoder, Tag::Orientation);

    // Image properties
    info.compression = read_u16_tag(decoder, Tag::Compression);
    info.photometric = read_u16_tag(decoder, Tag::PhotometricInterpretation);
    info.samples_per_pixel = read_u16_tag(decoder, Tag::SamplesPerPixel);
    info.extra_samples = decoder
        .find_tag(Tag::ExtraSamples)
        .ok()
        .flatten()
        .and_then(|v| v.into_u16_vec().ok())
        .unwrap_or_default();
    let sample_format = decoder
        .get_tag_u16_vec(Tag::SampleFormat)
        .ok()
        .and_then(|formats| formats.first().copied());
    info.is_float = sample_format == Some(3);
    info.is_signed = sample_format == Some(2);

    // Page name
    info.page_name = read_ascii_tag(decoder, TAG_PAGE_NAME);
}

/// Probe TIFF metadata without decoding pixels.
#[track_caller]
// TODO: migrate to Decoder::open() + next_image() when tiff 0.12 releases
pub fn probe(data: &[u8]) -> Result<TiffInfo> {
    // Mirror `decode`: the entire image-tiff interaction (open + dimension /
    // colortype reads + metadata extraction) runs inside `catch_unwind`,
    // because a crafted IFD/strip-offset can panic in image-tiff's metadata
    // layer. A caught panic maps to a `TiffError::Decode`.
    let guarded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<TiffInfo> {
        let cursor = std::io::Cursor::new(data);
        // Probe has no caller config, so it runs under the DEFAULT decode
        // limits: image-tiff's IFD-value / intermediate-buffer caps must apply
        // to metadata reads on untrusted input too (zenextras#3).
        let mut decoder = tiff::decoder::Decoder::new(cursor)
            .map_err(|e| at!(TiffError::from_tiff(e)))?
            .with_limits(derive_tiff_limits(&TiffDecodeConfig::default()));
        let (width, height) = decoder
            .dimensions()
            .map_err(|e| at!(TiffError::from_tiff(e)))?;
        let color_type = TiffColorType::from_tiff(
            decoder
                .colortype()
                .map_err(|e| at!(TiffError::from_tiff(e)))?,
        );

        let mut info = TiffInfo {
            width,
            height,
            channels: color_type.num_samples(),
            bit_depth: color_type.bit_depth(),
            color_type,
            // Cannot determine float/signed without reading; probe defaults to false.
            is_float: false,
            is_signed: false,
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
            pyramid: false,
            primary_pages: 0,
        };

        extract_metadata(&mut decoder, &mut info);
        summarize_pages(&mut decoder, &mut info, true);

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
/// Supports all color types and sample depths that the `tiff` crate can decode:
/// Gray, GrayAlpha, RGB, RGBA, CMYK, YCbCr, Palette — in u8, u16, u32, u64,
/// i8, i16, i32, i64, f16, f32, f64.
///
/// The output pixel format depends on the source:
/// - Gray/GrayAlpha 8-bit → Gray8/GrayAlpha8
/// - Gray/GrayAlpha 16-bit → Gray16/GrayAlpha16
/// - Gray/GrayAlpha float → GrayF32/GrayAlphaF32
/// - RGB/RGBA 8-bit → RGB8/RGBA8
/// - RGB/RGBA 16-bit → RGB16/RGBA16
/// - RGB/RGBA float → RGBF32/RGBAF32
/// - CMYK/CMYKA 8-bit → RGBA8 (converted)
/// - CMYK/CMYKA 16-bit → RGBA16 (converted)
/// - CMYK/CMYKA float → RGBAF32 (converted)
/// - Palette → RGB8 or RGBA8 (expanded)
/// - All other high-depth integer types are widened to the next supported depth.
///
/// The `cancel` signal is checked before the decode; pass `&Unstoppable` when
/// cancellation is not needed.
#[track_caller]
// TODO: migrate to Decoder::open() + next_image() when tiff 0.12 releases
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
    let guarded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Decoded> {
        let cursor = SelectedIfd {
            inner: std::io::Cursor::new(data),
            first_ifd,
        };
        let mut decoder = tiff::decoder::Decoder::new(cursor)
            .map_err(|e| at!(TiffError::from_tiff(e)))?
            // Bound image-tiff's intermediate/decoding-buffer allocations so
            // an inflated strip/tile count can't allocate large intermediates
            // under our pixel/memory cap.
            .with_limits(limits);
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
        let peak_factor = decode_peak_factor(color_type);
        config.validate(width, height, output_bpp as u32, peak_factor)?;

        // Extract metadata before decoding pixels, because image reading
        // repositions the stream and may interfere with tag reads.
        let mut info = TiffInfo {
            width,
            height,
            channels: color_type.num_samples(),
            bit_depth: color_type.bit_depth(),
            color_type,
            is_float: false,
            is_signed: false,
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
            pyramid: false,
            primary_pages: 0,
        };

        extract_metadata(&mut decoder, &mut info);
        if first_ifd.is_none() {
            summarize_pages(&mut decoder, &mut info, false);
        }

        if info.extra_samples.len() > 1 {
            return Err(at!(TiffError::UnsupportedFeature(
                "TIFF has multiple extra samples".into()
            )));
        }

        // image-tiff decodes old-style JPEG, but zentiff does not take it yet: its tables sit
        // at offsets the inventory's IFD walk cannot yet locate (zenmeta's `jpeg_table` rule,
        // zencodec PR 168), and every decoded byte must be accounted for there.
        if info.compression == Some(6) {
            return Err(at!(TiffError::UnsupportedFeature(
                "old-style JPEG (compression 6) is not decoded yet".into()
            )));
        }

        // JPEG pages zenjpeg handles decode there, already as RGB (or gray),
        // byte-identical to libtiff with libjpeg-turbo.
        #[cfg(feature = "zenjpeg")]
        let jpeg =
            crate::jpeg::decode_page(&mut decoder, data, width, height, config.alloc_pref, cancel)?;
        #[cfg(not(feature = "zenjpeg"))]
        let jpeg: Option<tiff::decoder::DecodingResult> = None;
        // YCbCr samples from image-tiff need converting; zenjpeg already returned RGB, so its
        // pages never read YCbCrCoefficients / ReferenceBlackWhite.
        let ycbcr = match color_type {
            TiffColorType::YCbCr(bits) if jpeg.is_none() => {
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

        let (result, num_planes) = match jpeg.or(fax) {
            Some(result) => (result, 1),
            None => {
                // Use read_image_to_buffer instead of read_image to support planar
                // images. read_image() only reads the first plane for planar TIFFs
                // (known bug).
                let layout = decoder
                    .image_buffer_layout()
                    .map_err(|e| at!(TiffError::from_tiff(e)))?;
                let mut result = tiff::decoder::DecodingResult::U8(Vec::new());
                decoder
                    .read_image_to_buffer(&mut result)
                    .map_err(|e| at!(TiffError::from_tiff(e)))?;
                (result, layout.planes)
            }
        };

        let (is_float, is_signed) = result_format_flags(&result);
        info.is_float = is_float;
        info.is_signed = is_signed;

        #[cfg(feature = "_palette")]
        let color_map = decoder
            .find_tag(Tag::ColorMap)
            .map_err(|e| at!(TiffError::from_tiff(e)))?
            .map(|v| v.into_u16_vec())
            .transpose()
            .map_err(|e| at!(TiffError::from_tiff(e)))?;
        #[cfg(not(feature = "_palette"))]
        let color_map: Option<Vec<u16>> = None;

        Ok((info, result, num_planes, color_map, ycbcr))
    }));

    let (info, mut result, num_planes, color_map, ycbcr) = match guarded {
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

    // For planar images, interleave planes into contiguous pixel data.
    if num_planes > 1 {
        result = interleave_planes(
            result,
            width,
            height,
            num_planes,
            color_type,
            config.alloc_pref,
        )?;
    }

    if let Some(ycbcr) = ycbcr {
        ycbcr.convert(&mut result)?;
    }

    if info.extra_samples == [1] && matches!(color_type, TiffColorType::CMYKA(_)) {
        // The CMYK-to-RGB conversion assumes unassociated ink values.
        return Err(at!(TiffError::UnsupportedFeature(
            "CMYK with associated (premultiplied) alpha".into()
        )));
    }

    let pixels = convert_to_pixel_buffer(&info, result, color_map.as_deref(), config.alloc_pref)?;

    let mut pixels = if let Some(icc) = &info.icc_profile {
        let source = match &pixels.format().color() {
            ColorSpace::Icc { profile, .. } => profile.clone(),
            _ => Arc::from(icc.as_slice()),
        };
        pixels.with_origin(ColorOrigin::from_icc(source))
    } else {
        pixels
    };

    if matches!(
        pixels.format().layout().sample(),
        SampleType::U8 | SampleType::U16
    ) && let Ok(depth) = zenpixels::sample::ExactDepth::measure(&pixels.as_view())
    {
        pixels.assume_claims(pixels.attached_claims().with_depth(depth));
    }
    cancel.check().map_err(|e| at!(TiffError::from(e)))?;
    Ok(TiffDecodeOutput { pixels, info })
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

    fn convert(&self, result: &mut tiff::decoder::DecodingResult) -> Result<()> {
        use tiff::decoder::DecodingResult as DR;
        match result {
            DR::U8(buf) if self.bits <= 8 => {
                for px in buf.as_chunks_mut::<3>().0 {
                    let rgb = self.pixel(px.map(f64::from), 255.0);
                    *px = rgb.map(|v| v as u8);
                }
            }
            DR::U16(buf) if self.bits <= 16 => {
                for px in buf.as_chunks_mut::<3>().0 {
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

/// Compute the output bytes per pixel for limit checking.
/// Fixed per-decode scratch (image-tiff decoder state, predictor rows, strip
/// staging) added on top of the per-pixel peak. The measured intercept was
/// ~350 KiB (benchmarks/tiff_decode_mem_2026-06-23.tsv); 512 KiB is a small
/// defensive round-up. Kept well under 1 MiB so a tiny image still decodes under
/// a 1 MiB cap (the fixed cost must not, on its own, exhaust a sane budget).
const DECODE_SCRATCH_BYTES: u64 = 1 << 19;

/// Measured peak-working-set multiplier over the output buffer for decoding a
/// `ct` image (heaptrack sweep, 2026-06-23). The 8-bit interleaved formats let
/// image-tiff's `U8` decode buffer be *moved* into the output (`bytemuck`
/// zero-copy cast) → ~1× output. Every other path — CMYK→RGBA, palette→RGB,
/// 16-bit/float widening, sub-byte unpack — allocates a fresh converted output
/// while image-tiff's source buffer is still live → ~2× output.
fn decode_peak_factor(ct: TiffColorType) -> u64 {
    use self::TiffColorType::{Gray, GrayA, RGB, RGBA};
    match ct {
        Gray(8) | GrayA(8) | RGB(8) | RGBA(8) => 1,
        _ => 2,
    }
}

fn output_bytes_per_pixel(ct: TiffColorType) -> usize {
    let channels = match ct {
        TiffColorType::CMYK(_) | TiffColorType::CMYKA(_) => 4, // converted to RGBA
        TiffColorType::Palette(_) => 3,                        // expanded to RGB
        TiffColorType::Multiband { num_samples: 2, .. } => 2,  // GrayAlpha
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
    let color = if order.is_gray_family() {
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

pub(crate) fn descriptor_for(ct: TiffColorType, is_float: bool) -> PixelFormat {
    let order = match ct {
        TiffColorType::Gray(_) | TiffColorType::Multiband { num_samples: 1, .. } => {
            ChannelOrder::Gray
        }
        TiffColorType::GrayA(_) | TiffColorType::Multiband { num_samples: 2, .. } => {
            ChannelOrder::GrayAlpha
        }
        TiffColorType::RGB(_)
        | TiffColorType::YCbCr(_)
        | TiffColorType::Palette(_)
        | TiffColorType::Multiband { num_samples: 3, .. } => ChannelOrder::Rgb,
        _ => ChannelOrder::Rgba,
    };
    let sample = match ct {
        TiffColorType::Palette(_) => SampleType::U8,
        _ if ct.bit_depth() <= 8 => SampleType::U8,
        _ if is_float => SampleType::F32,
        _ => SampleType::U16,
    };
    pixel_spec(order, sample)
}

pub(crate) fn descriptor_for_info(info: &TiffInfo) -> Result<PixelFormat> {
    let mut spec = descriptor_for(info.color_type, info.is_float);
    let invalid_format = |error: whereat::At<zenpixels::ColorError>| {
        at!(TiffError::Buffer(zenpixels::BufferError::InvalidFormat(
            *error.error()
        )))
    };
    spec = match info.extra_samples.as_slice() {
        [] => spec,
        // image-tiff discards an unspecified extra on RGB. The decoded
        // raster is RGB, even though each stored pixel occupies four samples.
        [0] if info.photometric == Some(2) && info.samples_per_pixel == Some(4) => spec,
        [1 | 2] if spec.layout().order().has_alpha_slot() => spec
            .with_alpha(if info.extra_samples[0] == 1 {
                AlphaMode::Premultiplied
            } else {
                AlphaMode::Straight
            })
            .map_err(invalid_format)?,
        _ => {
            return Err(at!(TiffError::UnsupportedFeature(
                "TIFF ExtraSamples layout is unsupported".into()
            )));
        }
    };
    if let Some(icc) = &info.icc_profile
        && let Some(class) = icc_color_space(icc)
    {
        let layout = spec.layout();
        let compatible = match class {
            IccColorSpace::Gray => layout.order().is_gray_family(),
            IccColorSpace::Rgb => {
                layout.order().is_rgb_family()
                    && !matches!(
                        info.color_type,
                        TiffColorType::CMYK(_) | TiffColorType::CMYKA(_)
                    )
            }
            _ => false,
        };
        if compatible {
            let color = ColorSpace::from_icc(
                Arc::from(icc.as_slice()),
                spec.color().alpha(),
                RenderingIntent::RelativeColorimetric,
            )
            .map_err(invalid_format)?;
            spec = PixelFormat::new(layout, color).map_err(invalid_format)?;
        }
    }
    Ok(spec)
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
) -> Result<PixelBuf> {
    let (width, height, color_type) = (info.width, info.height, info.color_type);
    let descriptor = descriptor_for_info(info)?;
    match color_type {
        #[cfg(feature = "_palette")]
        TiffColorType::Palette(bits) => {
            let map = color_map
                .ok_or_else(|| at!(TiffError::Decode("palette image missing color map".into())))?;
            expand_palette(width, height, bits, result, map, alloc_pref)
        }
        #[cfg(not(feature = "_palette"))]
        TiffColorType::Palette(_) => Err(at!(TiffError::UnsupportedFeature(
            "palette TIFF decoding requires the `_palette` feature \
                 (blocked on tiff crate 0.12+ release)"
                .into(),
        ))),
        TiffColorType::CMYK(_) => {
            convert_cmyk(width, height, color_type, result, false, alloc_pref)
        }
        TiffColorType::CMYKA(_) => {
            convert_cmyk(width, height, color_type, result, true, alloc_pref)
        }
        _ => result_to_buffer(width, height, color_type, result, descriptor, alloc_pref),
    }
}

fn adopt_samples<T: TypedElement>(
    samples: Vec<T>,
    width: u32,
    height: u32,
    spec: PixelFormat,
) -> Result<PixelBuf> {
    PixelBuf::from_typed(samples, width, height, spec).map_err(|err| err.map_error(TiffError::from))
}

/// Unpack sub-byte samples (1, 2, 4, 6-bit) packed into bytes to one byte per sample.
///
/// The tiff crate returns packed data for sub-8-bit depths: e.g., 8 pixels per byte
/// A packed sub-byte buffer must hold every byte-padded row the IFD dims
/// imply; the sub-byte unpackers slice rows unchecked after this passes.
/// Untrusted dims × a short strip buffer used to index-panic instead of
/// erroring (zenextras#3).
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

/// for 1-bit, 4 pixels per byte for 2-bit, etc. Each row is padded to byte boundary.
/// This function expands to one sample per byte, scaled to full 0-255 range.
fn unpack_subbyte(
    packed: &[u8],
    width: u32,
    height: u32,
    bits: u8,
    num_channels: u16,
    alloc_pref: AllocPref,
) -> Result<Vec<u8>> {
    let samples_per_row = width as usize * num_channels as usize;
    let pixel_count = samples_per_row * height as usize;
    // Full-image sample buffer sized from the (untrusted) IFD dims → fallible.
    let mut out = vec_with_capacity(alloc_pref, true, pixel_count)?;

    // Scale factor: map max value for this bit depth to 255
    let max_val = (1u16 << bits) - 1;

    let bits_per_row = samples_per_row * bits as usize;
    let packed_row_bytes = bits_per_row.div_ceil(8);
    check_packed_len(packed, packed_row_bytes, height)?;

    for row in 0..height as usize {
        let row_start = row * packed_row_bytes;
        let row_data = &packed[row_start..row_start + packed_row_bytes];

        let mut bit_offset = 0usize;
        for _ in 0..samples_per_row {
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
            out.push(scaled);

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
    _color_type: TiffColorType,
    alloc_pref: AllocPref,
) -> Result<tiff::decoder::DecodingResult> {
    use tiff::decoder::DecodingResult as DR;

    // Full-image interleave scratch sized from the (untrusted) IFD dims →
    // default fallible.
    const SITE_FALLIBLE: bool = true;

    // plane_size * num_planes, overflow-guarded (defensive against an inflated
    // SamplesPerPixel under a small width*height).
    let interleaved_len = |plane_size: usize| -> Result<usize> {
        plane_size.checked_mul(num_planes).ok_or_else(|| {
            at!(TiffError::LimitExceeded(alloc::format!(
                "planar buffer size overflow: {plane_size} * {num_planes}"
            )))
        })
    };

    match result {
        DR::U8(data) => {
            let plane_size = width as usize * height as usize;
            let total = interleaved_len(plane_size)?;
            if data.len() < total {
                // Only got partial planes — return what we have (single-plane fallback)
                return Ok(DR::U8(data));
            }
            let mut interleaved = vec_with_capacity(alloc_pref, SITE_FALLIBLE, total)?;
            for pixel in 0..plane_size {
                for plane in 0..num_planes {
                    interleaved.push(data[plane * plane_size + pixel]);
                }
            }
            Ok(DR::U8(interleaved))
        }
        DR::U16(data) => {
            let plane_size = width as usize * height as usize;
            let total = interleaved_len(plane_size)?;
            if data.len() < total {
                return Ok(DR::U16(data));
            }
            let mut interleaved = vec_with_capacity(alloc_pref, SITE_FALLIBLE, total)?;
            for pixel in 0..plane_size {
                for plane in 0..num_planes {
                    interleaved.push(data[plane * plane_size + pixel]);
                }
            }
            Ok(DR::U16(interleaved))
        }
        DR::U32(data) => {
            let plane_size = width as usize * height as usize;
            let total = interleaved_len(plane_size)?;
            if data.len() < total {
                return Ok(DR::U32(data));
            }
            let mut interleaved = vec_with_capacity(alloc_pref, SITE_FALLIBLE, total)?;
            for pixel in 0..plane_size {
                for plane in 0..num_planes {
                    interleaved.push(data[plane * plane_size + pixel]);
                }
            }
            Ok(DR::U32(interleaved))
        }
        DR::I8(data) => {
            let plane_size = width as usize * height as usize;
            let total = interleaved_len(plane_size)?;
            if data.len() < total {
                return Ok(DR::I8(data));
            }
            let mut interleaved = vec_with_capacity(alloc_pref, SITE_FALLIBLE, total)?;
            for pixel in 0..plane_size {
                for plane in 0..num_planes {
                    interleaved.push(data[plane * plane_size + pixel]);
                }
            }
            Ok(DR::I8(interleaved))
        }
        // Other types are uncommon in planar configs; pass through
        other => Ok(other),
    }
}

/// Convert a DecodingResult to raw bytes matching the target descriptor.
///
/// Handles sub-byte unpacking, type conversion, and channel count adjustment.
#[track_caller]
fn result_to_buffer(
    width: u32,
    height: u32,
    color_type: TiffColorType,
    result: tiff::decoder::DecodingResult,
    descriptor: PixelFormat,
    alloc_pref: AllocPref,
) -> Result<PixelBuf> {
    use tiff::decoder::DecodingResult as DR;

    let target_ct = descriptor.layout().sample();
    let target_channels = descriptor.layout().channels();
    let bit_depth = color_type.bit_depth();
    let src_channels = color_type.num_samples();

    // Handle sub-byte packed data (1, 2, 4, 6-bit depths)
    if bit_depth < 8
        && target_ct == SampleType::U8
        && let DR::U8(packed) = result
    {
        let mut expanded =
            unpack_subbyte(&packed, width, height, bit_depth, src_channels, alloc_pref)?;

        // If source has fewer channels than target, adjust
        if (src_channels as usize) < target_channels {
            expanded = expand_channels(
                &expanded,
                src_channels as usize,
                target_channels,
                width,
                height,
                alloc_pref,
            )?;
        } else if (src_channels as usize) > target_channels {
            expanded = truncate_channels(
                &expanded,
                src_channels as usize,
                target_channels,
                width,
                height,
                alloc_pref,
            )?;
        }

        return adopt_samples(expanded, width, height, descriptor);
    }

    // Handle Multiband channel count mismatch (e.g., 5-channel source → 4-channel RGBA)
    let needs_channel_adjust = matches!(color_type, TiffColorType::Multiband { .. })
        && (src_channels as usize) != target_channels;

    match (result, target_ct) {
        // Direct 8-bit passthrough
        (DR::U8(v), SampleType::U8) => {
            let samples = if needs_channel_adjust {
                adjust_channels_u8(
                    v,
                    src_channels as usize,
                    target_channels,
                    width,
                    height,
                    alloc_pref,
                )?
            } else {
                v
            };
            adopt_samples(samples, width, height, descriptor)
        }

        // Direct 16-bit passthrough
        (DR::U16(v), SampleType::U16) => {
            let samples = if needs_channel_adjust {
                adjust_channels_u16(
                    v,
                    src_channels as usize,
                    target_channels,
                    width,
                    height,
                    alloc_pref,
                )?
            } else {
                v
            };
            adopt_samples(samples, width, height, descriptor)
        }

        // Direct f32 passthrough
        (DR::F32(v), SampleType::F32) => adopt_samples(v, width, height, descriptor),

        // Signed 8-bit → unsigned 8-bit (offset)
        (DR::I8(v), SampleType::U8) => {
            let samples: Vec<u8> = v
                .into_iter()
                .map(|s| s.wrapping_add(i8::MIN) as u8)
                .collect();
            adopt_samples(samples, width, height, descriptor)
        }

        // 16-bit signed → unsigned 16-bit (offset)
        (DR::I16(v), SampleType::U16) => {
            let u: Vec<u16> = v
                .into_iter()
                .map(|s| s.wrapping_add(i16::MIN) as u16)
                .collect();
            adopt_samples(u, width, height, descriptor)
        }

        // 32-bit unsigned → 16-bit (scale down)
        (DR::U32(v), SampleType::U16) => {
            let u: Vec<u16> = v.into_iter().map(|s| (s >> 16) as u16).collect();
            adopt_samples(u, width, height, descriptor)
        }

        // 64-bit unsigned → 16-bit (scale down)
        (DR::U64(v), SampleType::U16) => {
            let u: Vec<u16> = v.into_iter().map(|s| (s >> 48) as u16).collect();
            adopt_samples(u, width, height, descriptor)
        }

        // 32-bit signed → 16-bit (offset + scale)
        (DR::I32(v), SampleType::U16) => {
            let u: Vec<u16> = v
                .into_iter()
                .map(|s| ((s as i64 - i32::MIN as i64) >> 16) as u16)
                .collect();
            adopt_samples(u, width, height, descriptor)
        }

        // 64-bit signed → 16-bit (offset + scale)
        (DR::I64(v), SampleType::U16) => {
            let u: Vec<u16> = v
                .into_iter()
                .map(|s| ((s as i128 - i64::MIN as i128) >> 48) as u16)
                .collect();
            adopt_samples(u, width, height, descriptor)
        }

        // f16 → f32
        (DR::F16(v), SampleType::F32) => {
            let f: Vec<f32> = v.into_iter().map(|h| h.to_f32()).collect();
            adopt_samples(f, width, height, descriptor)
        }

        // f64 → f32
        (DR::F64(v), SampleType::F32) => {
            let f: Vec<f32> = v.into_iter().map(|d| d as f32).collect();
            adopt_samples(f, width, height, descriptor)
        }

        // 32-bit unsigned → f32 (normalize)
        (DR::U32(v), SampleType::F32) => {
            let f: Vec<f32> = v.into_iter().map(|u| u as f32 / u32::MAX as f32).collect();
            adopt_samples(f, width, height, descriptor)
        }

        _ => Err(at!(TiffError::UnsupportedFeature(alloc::format!(
            "cannot convert TIFF sample type to {target_ct:?}"
        )))),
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

/// Adjust channel count for U8 Multiband data.
fn adjust_channels_u8(
    data: Vec<u8>,
    src_ch: usize,
    dst_ch: usize,
    width: u32,
    height: u32,
    alloc_pref: AllocPref,
) -> Result<Vec<u8>> {
    if src_ch > dst_ch {
        truncate_channels(&data, src_ch, dst_ch, width, height, alloc_pref)
    } else {
        expand_channels(&data, src_ch, dst_ch, width, height, alloc_pref)
    }
}

/// Adjust channel count for U16 Multiband data.
fn adjust_channels_u16(
    data: Vec<u16>,
    src_ch: usize,
    dst_ch: usize,
    _width: u32,
    _height: u32,
    alloc_pref: AllocPref,
) -> Result<Vec<u16>> {
    let pixel_count = data.len() / src_ch;
    let total = channel_buf_len(pixel_count, dst_ch)?;
    if src_ch > dst_ch {
        // Full-image channel buffer → fallible default.
        // Preallocated slice writes, NOT per-element `Vec::push`. push pays a
        // capacity check per element and blocks vectorization; measured 13-40x
        // in the archived zentiff repo's benches/channel_expand.rs. `resize`
        // after a successful `vec_with_capacity` cannot reallocate, so the
        // fallible-allocation contract for untrusted input is preserved.
        let mut out = vec_with_capacity(alloc_pref, true, total)?;
        out.resize(total, 0u16);
        for (px, o) in data.chunks_exact(src_ch).zip(out.chunks_exact_mut(dst_ch)) {
            o[..dst_ch].copy_from_slice(&px[..dst_ch]);
        }
        Ok(out)
    } else {
        // Preallocated slice writes, NOT per-element `Vec::push`. push pays a
        // capacity check per element and blocks vectorization; measured 13-40x
        // in the archived zentiff repo's benches/channel_expand.rs. `resize`
        // after a successful `vec_with_capacity` cannot reallocate, so the
        // fallible-allocation contract for untrusted input is preserved.
        let mut out = vec_with_capacity(alloc_pref, true, total)?;
        // Fill with the pad value up front, so trailing channels need no work.
        out.resize(total, u16::MAX);
        for (px, o) in data.chunks_exact(src_ch).zip(out.chunks_exact_mut(dst_ch)) {
            o[..src_ch].copy_from_slice(px);
        }
        Ok(out)
    }
}

/// Truncate extra channels from interleaved data.
fn truncate_channels(
    data: &[u8],
    src_ch: usize,
    dst_ch: usize,
    _width: u32,
    _height: u32,
    alloc_pref: AllocPref,
) -> Result<Vec<u8>> {
    let pixel_count = data.len() / src_ch;
    let total = channel_buf_len(pixel_count, dst_ch)?;
    // Full-image channel buffer → fallible default.
    // Preallocated slice writes, NOT per-element `Vec::push`. push pays a
    // capacity check per element and blocks vectorization; measured 13-40x
    // in the archived zentiff repo's benches/channel_expand.rs. `resize`
    // after a successful `vec_with_capacity` cannot reallocate, so the
    // fallible-allocation contract for untrusted input is preserved.
    let mut out = vec_with_capacity(alloc_pref, true, total)?;
    out.resize(total, 0u8);
    for (px, o) in data.chunks_exact(src_ch).zip(out.chunks_exact_mut(dst_ch)) {
        o[..dst_ch].copy_from_slice(&px[..dst_ch]);
    }
    Ok(out)
}

/// Expand channels by padding (e.g., 2ch gray+alpha → stays as-is if target matches,
/// or pads with 255 for extra channels).
fn expand_channels(
    data: &[u8],
    src_ch: usize,
    dst_ch: usize,
    _width: u32,
    _height: u32,
    alloc_pref: AllocPref,
) -> Result<Vec<u8>> {
    let pixel_count = data.len() / src_ch;
    let total = channel_buf_len(pixel_count, dst_ch)?;
    // Full-image channel buffer → fallible default.
    // Preallocated slice writes, NOT per-element `Vec::push`. push pays a
    // capacity check per element and blocks vectorization; measured 13-40x
    // in the archived zentiff repo's benches/channel_expand.rs. `resize`
    // after a successful `vec_with_capacity` cannot reallocate, so the
    // fallible-allocation contract for untrusted input is preserved.
    let mut out = vec_with_capacity(alloc_pref, true, total)?;
    // Fill with the pad value up front, so trailing channels need no work.
    out.resize(total, 255u8);
    for (px, o) in data.chunks_exact(src_ch).zip(out.chunks_exact_mut(dst_ch)) {
        o[..src_ch].copy_from_slice(px);
    }
    Ok(out)
}

/// Convert CMYK/CMYKA to RGBA.
#[track_caller]
fn convert_cmyk(
    width: u32,
    height: u32,
    _color_type: TiffColorType,
    result: tiff::decoder::DecodingResult,
    has_alpha: bool,
    alloc_pref: AllocPref,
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

            for (px, out) in data
                .chunks_exact(src_channels)
                .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
            {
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

            for (px, out) in data
                .chunks_exact(src_channels)
                .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
            {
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
            for (px, out) in data
                .chunks_exact(src_channels)
                .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
            {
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

            for (px, out) in data
                .chunks_exact(src_channels)
                .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
            {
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
    width: u32,
    height: u32,
    bits: u8,
    result: tiff::decoder::DecodingResult,
    color_map: &[u16],
    alloc_pref: AllocPref,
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

    let pixel_count = width as usize * height as usize;

    // Extract raw index values depending on bit depth
    let indices: Vec<usize> = match (bits, result) {
        (1..=7, DR::U8(packed)) => {
            // Sub-byte: extract raw indices from packed bits (no scaling)
            unpack_palette_indices(&packed, width, height, bits, alloc_pref)?
        }
        (8, DR::U8(data)) => {
            // 8-bit: indices are the raw bytes
            data.into_iter().map(|v| v as usize).collect()
        }
        (9..=16, DR::U16(data)) => {
            // 16-bit palette indices
            data.into_iter().map(|v| v as usize).collect()
        }
        _ => {
            return Err(at!(TiffError::UnsupportedFeature(alloc::format!(
                "unsupported palette bit depth: {bits}"
            ))));
        }
    };

    if indices.len() < pixel_count {
        return Err(at!(TiffError::Decode(alloc::format!(
            "palette data too short: {} indices for {} pixels",
            indices.len(),
            pixel_count
        ))));
    }

    // Full-image RGB output → fallible default.
    // Slice writes rather than per-element push (see the CMYK arms). The
    // out-of-range early return is unchanged: the zip visits indices in the same
    // order, so the same first bad index still aborts before any later write.
    let mut rgb = vec_zeroed(alloc_pref, true, channel_buf_len(pixel_count, 3)?)?;
    for (&idx, out) in indices[..pixel_count]
        .iter()
        .zip(rgb.as_chunks_mut::<3>().0.iter_mut())
    {
        if idx >= num_entries {
            return Err(at!(TiffError::Decode(alloc::format!(
                "palette index {idx} out of range (max {})",
                num_entries - 1
            ))));
        }
        // Color map layout: [R0..Rn, G0..Gn, B0..Bn]
        out[0] = (color_map[idx] >> 8) as u8;
        out[1] = (color_map[num_entries + idx] >> 8) as u8;
        out[2] = (color_map[2 * num_entries + idx] >> 8) as u8;
    }

    let desc = pixel_spec(ChannelOrder::Rgb, SampleType::U8);
    adopt_samples(rgb, width, height, desc)
}

/// Extract raw palette indices from sub-byte packed data (no scaling).
///
/// Unlike `unpack_subbyte`, this returns the raw index values without
/// scaling to 0-255, since they will be used for palette lookup.
#[cfg(feature = "_palette")]
fn unpack_palette_indices(
    packed: &[u8],
    width: u32,
    height: u32,
    bits: u8,
    alloc_pref: AllocPref,
) -> Result<Vec<usize>> {
    let samples_per_row = width as usize;
    let pixel_count = samples_per_row * height as usize;
    // Full-image index buffer sized from the IFD dims → fallible default.
    let mut out = vec_with_capacity(alloc_pref, true, pixel_count)?;

    let bits_per_row = samples_per_row * bits as usize;
    let packed_row_bytes = bits_per_row.div_ceil(8);
    check_packed_len(packed, packed_row_bytes, height)?;

    for row in 0..height as usize {
        let row_start = row * packed_row_bytes;
        let row_data = &packed[row_start..row_start + packed_row_bytes];

        let mut bit_offset = 0usize;
        for _ in 0..samples_per_row {
            let byte_idx = bit_offset / 8;
            let bit_in_byte = bit_offset % 8;

            let raw = if bit_in_byte + bits as usize <= 8 {
                let shift = 8 - bit_in_byte - bits as usize;
                ((row_data[byte_idx] >> shift) & ((1u8 << bits) - 1)) as usize
            } else {
                let combined = ((row_data[byte_idx] as u16) << 8)
                    | row_data.get(byte_idx + 1).copied().unwrap_or(0) as u16;
                let shift = 16 - bit_in_byte - bits as usize;
                (((combined >> shift) & ((1u16 << bits) - 1)) as u8) as usize
            };

            out.push(raw);
            bit_offset += bits as usize;
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let d = descriptor_for(TiffColorType::Gray(8), false);
        assert_eq!(d.layout().sample(), SampleType::U8);
        assert_eq!(d.layout().order(), ChannelOrder::Gray);
    }

    #[test]
    fn descriptor_for_rgb16() {
        let d = descriptor_for(TiffColorType::RGB(16), false);
        assert_eq!(d.layout().sample(), SampleType::U16);
        assert_eq!(d.layout().order(), ChannelOrder::Rgb);
    }

    #[test]
    fn descriptor_for_rgba_float() {
        let d = descriptor_for(TiffColorType::RGBA(32), true);
        assert_eq!(d.layout().sample(), SampleType::F32);
        assert_eq!(d.layout().order(), ChannelOrder::Rgba);
    }

    #[test]
    fn descriptor_for_cmyk() {
        let d = descriptor_for(TiffColorType::CMYK(8), false);
        assert_eq!(d.layout().order(), ChannelOrder::Rgba);
    }

    #[test]
    fn descriptor_for_palette() {
        let d = descriptor_for(TiffColorType::Palette(8), false);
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
        );
        assert_eq!(d.layout().order(), ChannelOrder::GrayAlpha);
        assert_eq!(d.layout().sample(), SampleType::U8);
    }

    /// Untrusted dims against a short packed buffer must error, not panic
    /// (zenextras#3): 3 rows of 1-bit 8-px data need 3 bytes; give 2.
    #[test]
    fn unpack_subbyte_short_buffer_errors_instead_of_panicking() {
        let packed = [0b1010_1010u8, 0b0101_0101];
        let r = std::panic::catch_unwind(|| {
            unpack_subbyte(&packed, 8, 3, 1, 1, AllocPref::CodecDefault)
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
            unpack_palette_indices(&packed, 4, 2, 4, AllocPref::CodecDefault)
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
        let result = unpack_subbyte(&packed, 8, 1, 1, 1, AllocPref::CodecDefault).unwrap();
        assert_eq!(result, vec![255, 0, 255, 255, 0, 255, 0, 0]);
    }

    #[test]
    fn unpack_2bit() {
        // 4 pixels wide, 1 row, 2-bit: packed = [0b11_10_01_00]
        let packed = vec![0b11_10_01_00];
        let result = unpack_subbyte(&packed, 4, 1, 2, 1, AllocPref::CodecDefault).unwrap();
        assert_eq!(result, vec![255, 170, 85, 0]);
    }

    #[test]
    fn unpack_4bit() {
        // 2 pixels wide, 1 row, 4-bit: packed = [0xF0]
        let packed = vec![0xF0];
        let result = unpack_subbyte(&packed, 2, 1, 4, 1, AllocPref::CodecDefault).unwrap();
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
