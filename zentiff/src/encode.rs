//! TIFF encoding.

use crate::tiff;
use crate::tiff::tags::ExtraSamples;
use crate::tiff::tags::Tag;
use alloc::vec::Vec;
use enough::Stop;
use tiff::encoder::colortype::{self, ColorType};
use tiff::tags::{PhotometricInterpretation, SampleFormat};
use whereat::{ResultAtExt, at};
use zenpixels::{AlphaMode, ChannelOrder, Orientation, PixelFormat, PixelView, SampleType};

use crate::error::{Result, TiffError};
pub(crate) mod output;
mod packed;
use output::Output;

/// Lowered, format-agnostic metadata to embed in the encoded TIFF.
///
/// All fields are already resolved (color-emit policy applied, EXIF filtered):
/// the encoder writes them verbatim, deciding only the correct IFD/tag for each.
/// Kept free of any `zencodec` types so the core encoder stays feature-agnostic;
/// the `codec` module lowers `zencodec::Metadata` into this.
#[derive(Clone, Debug, Default)]
#[cfg(feature = "zencodec")]
pub(crate) struct TiffEncodeMeta {
    /// ICC profile bytes → IFD0 tag 34675.
    pub icc: Option<Vec<u8>>,
    /// XMP packet bytes → IFD0 tag 700.
    pub xmp: Option<Vec<u8>>,
    /// Embedded EXIF blob (a standalone little/big-endian TIFF: a header → IFD0
    /// → optional EXIF sub-IFD via tag 0x8769 → optional GPS sub-IFD via tag
    /// 0x8825). It is *decomposed* and routed into the output TIFF's native IFDs:
    /// IFD0 descriptive tags (Make/Model/Copyright/DateTime/…) → output IFD0;
    /// the EXIF sub-IFD's tags → native EXIF sub-IFD (tag 34665); the GPS
    /// sub-IFD's tags → native GPS sub-IFD (tag 34853). Baseline/structural tags
    /// that the encoder sets itself (orientation, resolution, strip layout) and
    /// the IFD-pointer tags (0x8769/0x8825/0xA005) are reconstructed, not copied.
    pub exif: Option<Vec<u8>>,
    /// Pending display transform for IFD0 tag 274.
    pub orientation: Orientation,
}

/// Compression method for TIFF encoding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Compression {
    /// No compression.
    #[default]
    Uncompressed,
    /// LZW compression (requires `lzw` feature).
    Lzw,
    /// DEFLATE/zlib compression (requires `deflate` feature).
    Deflate,
    /// PackBits run-length encoding.
    PackBits,
}

impl Compression {
    pub(crate) const fn effort_tier(self) -> u8 {
        match self {
            Self::Uncompressed => 0,
            Self::PackBits => 1,
            Self::Lzw => 2,
            Self::Deflate => 3,
        }
    }

    const fn supports_prediction(self) -> bool {
        matches!(self, Self::Lzw | Self::Deflate)
    }

    #[track_caller]
    pub(crate) fn to_tiff(self) -> Result<tiff::encoder::Compression> {
        match self {
            Self::Uncompressed => Ok(tiff::encoder::Compression::Uncompressed),
            #[cfg(feature = "lzw")]
            Self::Lzw => Ok(tiff::encoder::Compression::Lzw),
            #[cfg(not(feature = "lzw"))]
            Self::Lzw => Err(at!(TiffError::InvalidInput(
                "LZW compression requires the `lzw` feature".into(),
            ))),
            #[cfg(feature = "deflate")]
            Self::Deflate => Ok(tiff::encoder::Compression::Deflate(
                tiff::encoder::DeflateLevel::Balanced,
            )),
            #[cfg(not(feature = "deflate"))]
            Self::Deflate => Err(at!(TiffError::InvalidInput(
                "Deflate compression requires the `deflate` feature".into(),
            ))),
            Self::PackBits => Ok(tiff::encoder::Compression::Packbits),
        }
    }
}

/// Predictor for TIFF encoding.
///
/// Predictors simplify pixel data before compression, improving ratios.
/// Horizontal differencing works well with LZW (~35% improvement).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Predictor {
    /// No prediction.
    #[default]
    None,
    /// Horizontal differencing for integers; floating-point prediction for IEEE samples.
    Horizontal,
}

impl Predictor {
    fn to_tiff(self) -> tiff::encoder::Predictor {
        match self {
            Self::None => tiff::encoder::Predictor::None,
            Self::Horizontal => tiff::encoder::Predictor::Horizontal,
        }
    }
}

/// Encode configuration for TIFF operations.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct TiffEncodeConfig {
    /// Compression method.
    pub compression: Compression,
    /// Predictor (improves compression ratio).
    pub predictor: Predictor,
    /// Use BigTIFF format (64-bit offsets, supports >4GB files).
    pub big_tiff: bool,
}

impl TiffEncodeConfig {
    /// Create a config with LZW + horizontal prediction (good default).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set compression method.
    #[must_use]
    pub fn with_compression(mut self, compression: Compression) -> Self {
        self.compression = compression;
        self
    }

    /// Set predictor.
    #[must_use]
    pub fn with_predictor(mut self, predictor: Predictor) -> Self {
        self.predictor = predictor;
        self
    }

    /// Enable BigTIFF format for files >4GB.
    #[must_use]
    pub fn with_big_tiff(mut self, big: bool) -> Self {
        self.big_tiff = big;
        self
    }

    pub(crate) fn effective_predictor(&self, desc: &PixelFormat) -> tiff::encoder::Predictor {
        if !self.compression.supports_prediction() || !desc.layout().packing().is_full() {
            return tiff::encoder::Predictor::None;
        }
        effective_predictor(desc, self.predictor.to_tiff())
    }
}

impl Default for TiffEncodeConfig {
    fn default() -> Self {
        Self {
            compression: Compression::Lzw,
            predictor: Predictor::Horizontal,
            big_tiff: false,
        }
    }
}

/// Cross-codec uniformity bundle (`__expert` feature).
///
/// [`InternalParams`](internal_params::InternalParams) collects the
/// encoder knobs that codec-calibration sweeps and the picker training
/// pipeline want to drive externally, mirroring
/// `zenjpeg::encode::internal_params::InternalParams` so a single picker
/// model can emit the same bundle shape for every codec in the zen
/// family.
///
/// Production callers should use the per-axis builder methods on
/// [`TiffEncodeConfig`] directly
/// ([`with_compression`](TiffEncodeConfig::with_compression),
/// [`with_predictor`](TiffEncodeConfig::with_predictor),
/// [`with_big_tiff`](TiffEncodeConfig::with_big_tiff)). Reach for
/// [`InternalParams`](internal_params::InternalParams) only when you need
/// to vary calibration axes from outside the codec — e.g., from a Pareto
/// sweep harness or a learned picker that emits per-image axis values.
///
/// Each field is `Option<_>`. `None` means "leave the
/// [`TiffEncodeConfig`]'s existing value alone." This is partial-merge,
/// the same shape every zen codec's bundle uses, so callers can override
/// one axis at a time without spelling out the rest.
///
/// The bundled axes are exactly the three [`crate::sweep::SweepVariant`]
/// varies for TIFF (TIFF is lossless, so its whole curated space is the
/// trial-class container/compression knobs): the compression method, the
/// sample predictor, and the BigTIFF container layout.
#[cfg(feature = "__expert")]
pub mod internal_params {
    use super::{Compression, Predictor, TiffEncodeConfig};

    /// Bundle of advanced encoder tuning knobs. Expert-only.
    ///
    /// Intended for codec calibration sweeps and the picker training
    /// pipeline. Production callers should rely on the per-axis builder
    /// methods on [`TiffEncodeConfig`] instead.
    ///
    /// Every field is `Option<_>`. `None` means "leave the
    /// [`TiffEncodeConfig`]'s existing value alone." Apply with
    /// [`TiffEncodeConfig::with_internal_params`].
    ///
    /// `#[non_exhaustive]` so adding a new axis is a non-breaking change.
    ///
    /// ```ignore
    /// # #[cfg(feature = "__expert")]
    /// # {
    /// use zentiff::{Compression, Predictor, TiffEncodeConfig};
    /// use zentiff::internal_params::InternalParams;
    ///
    /// let cfg = TiffEncodeConfig::default().with_internal_params(InternalParams {
    ///     compression: Some(Compression::Deflate),
    ///     predictor: Some(Predictor::Horizontal),
    ///     ..Default::default()
    /// });
    /// # }
    /// ```
    #[derive(Clone, Copy, Debug, Default)]
    #[non_exhaustive]
    pub struct InternalParams {
        /// Override the compression method (the sweep's compression axis).
        ///
        /// Applied via [`TiffEncodeConfig::with_compression`]. Note that
        /// `Lzw`/`Deflate` require the matching cargo feature; encoding
        /// with an uncompiled method errors at encode time (not here).
        pub compression: Option<Compression>,

        /// Override the sample predictor (the sweep's predictor axis).
        ///
        /// Applied via [`TiffEncodeConfig::with_predictor`]. The predictor
        /// only transforms data a compressor consumes, so it is byte-inert
        /// under `Uncompressed` (and force-disabled for `GrayAlpha` at
        /// encode time — see the encoder's `effective_predictor`).
        pub predictor: Option<Predictor>,

        /// Toggle the BigTIFF (64-bit offsets) container layout (the
        /// sweep's container axis — trial-class byte overhead, useful at
        /// the tiny-file end of a size sweep).
        ///
        /// Applied via [`TiffEncodeConfig::with_big_tiff`].
        pub big_tiff: Option<bool>,
    }

    impl TiffEncodeConfig {
        /// Apply an [`InternalParams`] bundle, overriding each axis whose
        /// field is `Some(_)` and leaving the rest untouched
        /// (partial-merge).
        ///
        /// Each `Some` field routes through the corresponding builder
        /// setter, so this is exactly equivalent to calling those setters
        /// by hand.
        ///
        /// Cross-codec uniformity entry point (`__expert`-gated): mirrors
        /// `zenjpeg`'s `EncoderConfig::with_internal_params` so external
        /// pipelines can drive every zen codec with one bundle shape.
        #[must_use]
        pub fn with_internal_params(mut self, params: InternalParams) -> Self {
            if let Some(compression) = params.compression {
                self = self.with_compression(compression);
            }
            if let Some(predictor) = params.predictor {
                self = self.with_predictor(predictor);
            }
            if let Some(big_tiff) = params.big_tiff {
                self = self.with_big_tiff(big_tiff);
            }
            self
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn baseline() -> TiffEncodeConfig {
            TiffEncodeConfig::default()
        }

        /// Empty `InternalParams` (all `None`) leaves the config bytewise
        /// equivalent to the constructor default — debug-format equality
        /// is a coarse but reliable check that no field flipped.
        #[test]
        fn default_internal_params_is_noop() {
            let cfg = baseline();
            let cfg2 = baseline().with_internal_params(InternalParams::default());
            assert_eq!(format!("{cfg:?}"), format!("{cfg2:?}"));
        }

        #[test]
        fn compression_field_applies() {
            let cfg = baseline().with_internal_params(InternalParams {
                compression: Some(Compression::PackBits),
                ..Default::default()
            });
            assert_eq!(cfg.compression, Compression::PackBits);
        }

        #[test]
        fn predictor_field_applies() {
            // Default predictor is Horizontal; setting None must flip it.
            assert_eq!(baseline().predictor, Predictor::Horizontal);
            let cfg = baseline().with_internal_params(InternalParams {
                predictor: Some(Predictor::None),
                ..Default::default()
            });
            assert_eq!(cfg.predictor, Predictor::None);
        }

        #[test]
        fn big_tiff_field_applies() {
            assert!(!baseline().big_tiff);
            let cfg = baseline().with_internal_params(InternalParams {
                big_tiff: Some(true),
                ..Default::default()
            });
            assert!(cfg.big_tiff);
        }

        #[test]
        fn unset_fields_leave_values_alone() {
            // Start from big_tiff=true, then apply a bundle that doesn't
            // touch it — the true must survive.
            let cfg = baseline()
                .with_big_tiff(true)
                .with_internal_params(InternalParams {
                    compression: Some(Compression::Uncompressed),
                    ..Default::default()
                });
            assert!(
                cfg.big_tiff,
                "big_tiff=None must not reset an existing true"
            );
            assert_eq!(cfg.compression, Compression::Uncompressed);
        }

        /// All three fields together: each produces an observable state
        /// change vs the baseline.
        #[test]
        fn full_permutation_round_trip() {
            let cfg = baseline().with_internal_params(InternalParams {
                compression: Some(Compression::PackBits),
                predictor: Some(Predictor::None),
                big_tiff: Some(true),
            });
            assert_eq!(cfg.compression, Compression::PackBits);
            assert_eq!(cfg.predictor, Predictor::None);
            assert!(cfg.big_tiff);
        }
    }
}

/// The TIFF predictor to actually use for `desc`, given the requested one.
///
/// Preserve unpredicted GrayAlpha output. Other IEEE samples use TIFF's
/// byte-shuffled predictor when horizontal prediction is requested.
fn effective_predictor(
    desc: &PixelFormat,
    requested: tiff::encoder::Predictor,
) -> tiff::encoder::Predictor {
    if desc.layout().order() == ChannelOrder::GrayAlpha {
        tiff::encoder::Predictor::None
    } else if desc.layout().sample().is_float() && requested == tiff::encoder::Predictor::Horizontal
    {
        tiff::encoder::Predictor::FloatingPoint
    } else {
        requested
    }
}

/// Encode a PixelBuf to TIFF bytes.
///
/// Supports Gray, RGB and CMYK with optional alpha in full-width
/// unsigned and signed 8/16/32/64-bit or IEEE 16/32/64-bit samples.
/// Right-aligned unsigned 1–7, 9–15 and 17–31 bit samples are packed
/// at their declared depth. Convert narrow-range signals before encoding.
///
/// An active ICC profile and pending orientation are embedded without rotating
/// the raster. Opaque alpha is written at full opacity.
/// The encoder checks `cancel` before encoding, at each strip and after
/// finishing the directory. Pass `&Unstoppable` to disable cancellation.
#[track_caller]
pub fn encode(
    pixels: &PixelView<'_>,
    config: &TiffEncodeConfig,
    cancel: &dyn Stop,
) -> Result<Vec<u8>> {
    encode_impl(
        pixels,
        config,
        cancel,
        Output::default(),
        #[cfg(feature = "zencodec")]
        None,
    )
}

/// Encode a `PixelView` to TIFF, embedding the given metadata.
///
/// Like [`encode`], but writes ICC (tag 34675), XMP (tag 700), orientation
/// (tag 274 in IFD0), and a native EXIF sub-IFD (tag 34665) when present. The caller
/// has already resolved the ICC retention policy.
#[track_caller]
#[cfg(feature = "zencodec")]
pub(crate) fn encode_with_meta(
    pixels: &PixelView<'_>,
    config: &TiffEncodeConfig,
    meta: &TiffEncodeMeta,
    cancel: &dyn Stop,
    output: Output,
) -> Result<Vec<u8>> {
    encode_impl(pixels, config, cancel, output, Some(meta))
}

fn encode_impl(
    pixels: &PixelView<'_>,
    config: &TiffEncodeConfig,
    cancel: &dyn Stop,
    mut buf: Output,
    #[cfg(feature = "zencodec")] meta: Option<&TiffEncodeMeta>,
) -> Result<Vec<u8>> {
    cancel.check().map_err(|e| at!(TiffError::from(e)))?;

    let desc = pixels.format();
    validate_format(desc)?;

    let compression = config.compression.to_tiff()?;
    let predictor = config.effective_predictor(desc);
    macro_rules! write_page {
        ($encoder:expr) => {{
            let mut enc = $encoder
                .with_compression(compression)
                .with_predictor(predictor);
            #[cfg(feature = "zencodec")]
            if let Some(meta) = meta {
                write_image_with_meta(&mut enc, pixels, config, cancel, meta).at()?;
                return Ok(buf.into_inner());
            }
            write_image(&mut enc, pixels, config, cancel, |dir| {
                write_orientation(dir, pixels.orientation())?;
                if let Some(profile) = active_icc(desc) {
                    write_icc_profile(dir, profile)?;
                }
                Ok(())
            })
            .at()?;
        }};
    }

    if config.big_tiff {
        let enc = tiff::encoder::TiffEncoder::new_big(&mut buf)
            .map_err(|e| at!(TiffError::from_tiff(e)))?;
        write_page!(enc);
    } else {
        let enc =
            tiff::encoder::TiffEncoder::new(&mut buf).map_err(|e| at!(TiffError::from_tiff(e)))?;
        write_page!(enc);
    }

    Ok(buf.into_inner())
}

pub(crate) fn validate_format(desc: &PixelFormat) -> Result<()> {
    if desc.range() == Some(zenpixels::SignalRange::Narrow) {
        return Err(at!(TiffError::UnsupportedFeature(
            "narrow-range samples must be converted before TIFF encoding".into()
        )));
    }
    let layout = desc.layout();
    if !layout.packing().is_full()
        && !(matches!(layout.packing(), zenpixels::BitPacking::Lsb { .. })
            && matches!(
                (layout.sample(), layout.effective_bits()),
                (SampleType::U8, 1..=7) | (SampleType::U16, 9..=15) | (SampleType::U32, 17..=31)
            ))
    {
        return Err(at!(TiffError::InvalidInput(
            "TIFF requires full-width samples or native right-aligned packing".into()
        )));
    }
    Ok(())
}

// Target bounded work per strip. A row is the smallest independent unit.
pub(crate) fn strip_rows(config: &TiffEncodeConfig, row_bytes: u64, height: u32) -> u32 {
    if config.compression == Compression::PackBits {
        return 1;
    }
    ((128 * 1024 / row_bytes.max(1)) as u32).min(height).max(1)
}

/// Estimate simultaneous storage before the output buffer starts growing.
/// Include input, strip gather/alignment, prediction, offset/count tables
/// and the active compressor. Only one strip is live at a time.
#[cfg(feature = "zencodec")]
pub(crate) fn working_bytes(config: &TiffEncodeConfig, pixels: &PixelView<'_>) -> u64 {
    let row = pixels.row_bytes() as u64;
    let rows = strip_rows(config, row, pixels.height());
    let strips = u64::from(pixels.height().div_ceil(rows));
    let strip = row.saturating_mul(u64::from(rows));
    let scratch = match config.compression {
        Compression::Lzw => {
            // Streaming output plus a growing 12-bit dictionary.
            strip.clamp(256, tiff::encoder::LZW_STREAM_BUFFER as u64)
                + (8 << 10)
                + strip.min(4096) * 192
        }
        Compression::Deflate => (4u64 << 20).saturating_add(strip.saturating_mul(2)),
        Compression::PackBits => strip.saturating_mul(2),
        Compression::Uncompressed => 0,
    };
    row.saturating_mul(u64::from(pixels.height()))
        .saturating_add(strip.saturating_mul(3))
        .saturating_add(strips.saturating_mul(64))
        .saturating_add(8 << 10)
        .saturating_add(scratch)
}

// Opaque describes the signal, but only an all_opaque claim guarantees the
// stored alpha samples are canonical. TIFF readers will use those samples.
fn encode_bytes<'a>(
    pixels: &PixelView<'a>,
    cancel: &dyn Stop,
) -> Result<std::borrow::Cow<'a, [u8]>> {
    let layout = pixels.format().layout();
    if pixels.format().alpha() != AlphaMode::Opaque
        || !layout.order().has_alpha_slot()
        || pixels.attached_claims().all_opaque
    {
        return pixels
            .to_contiguous_bytes()
            .map_err(|err| err.map_error(TiffError::from));
    }
    let alpha: &[u8] = match layout.sample() {
        SampleType::U8 => &u8::MAX.to_ne_bytes(),
        SampleType::U16 => &u16::MAX.to_ne_bytes(),
        SampleType::U32 => &u32::MAX.to_ne_bytes(),
        SampleType::U64 => &u64::MAX.to_ne_bytes(),
        SampleType::I8 => &i8::MAX.to_ne_bytes(),
        SampleType::I16 => &i16::MAX.to_ne_bytes(),
        SampleType::I32 => &i32::MAX.to_ne_bytes(),
        SampleType::I64 => &i64::MAX.to_ne_bytes(),
        SampleType::F16 => &0x3c00u16.to_ne_bytes(),
        SampleType::F32 => &1.0f32.to_ne_bytes(),
        SampleType::F64 => &1.0f64.to_ne_bytes(),
        _ => {
            return Err(at!(TiffError::InvalidInput(
                "unsupported opaque sample".into()
            )));
        }
    };
    let bpp = layout.bytes_per_pixel();
    let len = pixels
        .row_bytes()
        .checked_mul(pixels.height() as usize)
        .ok_or_else(|| at!(TiffError::IntSizeOverflow))?;
    let mut bytes = crate::alloc_util::vec_with_capacity(Default::default(), true, len)?;
    for row in pixels.rows() {
        for chunk in row.chunks(8192 * bpp) {
            cancel.check().map_err(|e| at!(TiffError::from(e)))?;
            let start = bytes.len();
            bytes.extend_from_slice(chunk);
            for pixel in bytes[start..].chunks_exact_mut(bpp) {
                pixel[bpp - alpha.len()..].copy_from_slice(alpha);
            }
        }
    }
    Ok(std::borrow::Cow::Owned(bytes))
}

fn write_orientation<W: std::io::Write + std::io::Seek, K: tiff::encoder::TiffKind>(
    dir: &mut tiff::encoder::DirectoryEncoder<'_, W, K>,
    orientation: Orientation,
) -> Result<()> {
    if !orientation.is_identity() {
        dir.write_tag(Tag::Orientation, u16::from(orientation.to_exif()))
            .map_err(|e| at!(TiffError::from_tiff(e)))?;
    }
    Ok(())
}

pub(crate) fn active_icc(desc: &PixelFormat) -> Option<&alloc::sync::Arc<[u8]>> {
    match desc.color() {
        zenpixels::ColorSpace::Icc { profile, .. }
        | zenpixels::ColorSpace::Cmyk {
            icc: Some(profile), ..
        } => Some(profile),
        _ => None,
    }
}

/// Encode a PixelView to TIFF, appending to the provided output buffer.
#[track_caller]
pub fn encode_into(
    pixels: &PixelView<'_>,
    config: &TiffEncodeConfig,
    cancel: &dyn Stop,
    output: &mut Vec<u8>,
) -> Result<()> {
    let encoded = encode(pixels, config, cancel).at()?;
    output.try_reserve(encoded.len()).map_err(|_| {
        at!(TiffError::LimitExceeded(
            "TIFF output allocation failed".into()
        ))
    })?;
    output.extend_from_slice(&encoded);
    Ok(())
}

// Reuse each Gray type's sample format and predictor with a different
// photometric interpretation. The backend supplies the actual stride,
// including the optional ExtraSamples alpha, to both predictors.
struct Channels<C, const N: usize>(core::marker::PhantomData<C>);

impl<C: ColorType, const N: usize> ColorType for Channels<C, N> {
    type Inner = C::Inner;
    const TIFF_VALUE: PhotometricInterpretation = match N {
        1 => PhotometricInterpretation::BlackIsZero,
        3 => PhotometricInterpretation::RGB,
        4 => PhotometricInterpretation::CMYK,
        _ => unreachable!(),
    };
    const BITS_PER_SAMPLE: &'static [u16] = &[C::BITS_PER_SAMPLE[0]; N];
    const SAMPLE_FORMAT: &'static [SampleFormat] = &[C::SAMPLE_FORMAT[0]; N];

    fn horizontal_predict(row: &[C::Inner], samples: usize, result: &mut Vec<C::Inner>) {
        C::horizontal_predict(row, samples, result);
    }
    fn floating_point_predict(row: &[C::Inner], samples: usize, result: &mut Vec<u8>) {
        C::floating_point_predict(row, samples, result);
    }
}

fn write_image<W: std::io::Write + std::io::Seek, K: tiff::encoder::TiffKind>(
    enc: &mut tiff::encoder::TiffEncoder<W, K>,
    pixels: &PixelView<'_>,
    config: &TiffEncodeConfig,
    cancel: &dyn Stop,
    tags: impl FnOnce(&mut tiff::encoder::DirectoryEncoder<'_, W, K>) -> Result<()>,
) -> Result<()> {
    let desc = pixels.format();
    let order = desc.layout().order();
    macro_rules! write {
        ($ty:ty) => {{
            match order {
                ChannelOrder::Gray | ChannelOrder::GrayAlpha => {
                    write_samples::<_, _, Channels<$ty, 1>>(enc, pixels, config, cancel, tags)
                }
                ChannelOrder::Rgb | ChannelOrder::Rgba => {
                    write_samples::<_, _, Channels<$ty, 3>>(enc, pixels, config, cancel, tags)
                }
                ChannelOrder::Cmyk | ChannelOrder::Cmyka => {
                    write_samples::<_, _, Channels<$ty, 4>>(enc, pixels, config, cancel, tags)
                }
                _ => Err(at!(TiffError::InvalidInput(alloc::format!(
                    "cannot encode {order:?} to TIFF"
                )))),
            }
        }};
    }
    match desc.layout().sample() {
        SampleType::U8 => write!(colortype::Gray8),
        SampleType::U16 => write!(colortype::Gray16),
        SampleType::U32 => write!(colortype::Gray32),
        SampleType::U64 => write!(colortype::Gray64),
        SampleType::I8 => write!(colortype::GrayI8),
        SampleType::I16 => write!(colortype::GrayI16),
        SampleType::I32 => write!(colortype::GrayI32),
        SampleType::I64 => write!(colortype::GrayI64),
        SampleType::F16 => write!(colortype::Gray16Float),
        SampleType::F32 => write!(colortype::Gray32Float),
        SampleType::F64 => write!(colortype::Gray64Float),
        _ => Err(at!(TiffError::InvalidInput(
            "unsupported TIFF sample type".into()
        ))),
    }
}

fn aligned<T: bytemuck::Pod>(bytes: &[u8]) -> Result<std::borrow::Cow<'_, [T]>> {
    use std::borrow::Cow;
    match bytemuck::try_cast_slice(bytes) {
        Ok(s) => Ok(Cow::Borrowed(s)),
        Err(bytemuck::PodCastError::TargetAlignmentGreaterAndInputNotAligned) => {
            let mut words: Vec<T> =
                bytemuck::allocation::try_zeroed_vec(bytes.len() / size_of::<T>())
                    .map_err(|()| at!(TiffError::LimitExceeded("TIFF alignment buffer".into())))?;
            bytemuck::cast_slice_mut(&mut words).copy_from_slice(bytes);
            Ok(Cow::Owned(words))
        }
        Err(e) => Err(at!(TiffError::InvalidInput(alloc::format!(
            "invalid sample buffer: {e:?}"
        )))),
    }
}

fn tiff_alpha_sample(desc: &PixelFormat) -> ExtraSamples {
    match desc.color().alpha() {
        AlphaMode::Premultiplied => ExtraSamples::AssociatedAlpha,
        AlphaMode::Straight | AlphaMode::Opaque => ExtraSamples::UnassociatedAlpha,
        _ => ExtraSamples::Unspecified,
    }
}

fn write_samples<W, K, C>(
    enc: &mut tiff::encoder::TiffEncoder<W, K>,
    pixels: &PixelView<'_>,
    config: &TiffEncodeConfig,
    cancel: &dyn Stop,
    tags: impl FnOnce(&mut tiff::encoder::DirectoryEncoder<'_, W, K>) -> Result<()>,
) -> Result<()>
where
    W: std::io::Write + std::io::Seek,
    K: tiff::encoder::TiffKind,
    C: ColorType,
    C::Inner: bytemuck::Pod,
    [C::Inner]: tiff::encoder::TiffValue,
{
    let mut image = enc
        .new_image::<C>(pixels.width(), pixels.height())
        .map_err(|e| at!(TiffError::from_tiff(e)))?;
    if pixels.format().layout().order().has_alpha_slot() {
        let alpha = tiff_alpha_sample(pixels.format());
        image
            .extra_samples(&[alpha])
            .map_err(|e| at!(TiffError::from_tiff(e)))?;
    }
    tags(image.encoder())?;
    let rows = strip_rows(config, pixels.row_bytes() as u64, pixels.height());
    // Preserve the backend's RowsPerStrip tag when it already produces
    // the desired single strip. PackBits always has one row per strip.
    if rows < pixels.height() && config.compression != Compression::PackBits {
        image
            .rows_per_strip(rows)
            .map_err(|e| at!(TiffError::from_tiff(e)))?;
    }
    for y in (0..pixels.height()).step_by(rows as usize) {
        let strip = pixels
            .sub_rows(y, rows.min(pixels.height() - y))
            .map_err(|e| e.map_error(TiffError::from))?;
        let data = encode_bytes(&strip, cancel)?;
        cancel.check().map_err(|e| at!(TiffError::from(e)))?;
        let layout = pixels.format().layout();
        if layout.packing().is_full() {
            let samples = aligned::<C::Inner>(&data)?;
            image.write_compressed_strip(&samples, cancel)
        } else {
            let packed = packed::pack(&data, strip.row_bytes(), layout, cancel)?;
            image.write_packed_strip(&packed, u16::from(layout.effective_bits()), cancel)
        }
        .map_err(|e| at!(TiffError::from_tiff(e)))?;
    }
    image.finish().map_err(|e| at!(TiffError::from_tiff(e)))?;
    cancel.check().map_err(|e| at!(TiffError::from(e)))
}

/// Write a single image plus metadata tags using the `new_image` flow.
///
/// The EXIF and GPS sub-IFDs (if any) are written *first* — their offsets must
/// be known before the main IFD records the `ExifDirectory` (34665) / `GpsInfo`
/// (34853) pointers. The blob's IFD0 descriptive tags are written directly into
/// the main image directory (IFD0).
#[track_caller]
#[cfg(feature = "zencodec")]
pub(crate) fn write_image_with_meta<
    W: std::io::Write + std::io::Seek,
    K: tiff::encoder::TiffKind,
>(
    enc: &mut tiff::encoder::TiffEncoder<W, K>,
    pixels: &PixelView<'_>,
    config: &TiffEncodeConfig,
    cancel: &dyn Stop,
    meta: &TiffEncodeMeta,
) -> Result<()> {
    // 1. Decompose the EXIF blob into IFD0 / EXIF / GPS entries, then write the
    //    EXIF and GPS sub-IFDs before the main image so their offsets are known.
    //    A malformed blob decomposes to all-empty (skipped, never fatal).
    let decomposed = meta
        .exif
        .as_deref()
        .map(decompose_exif_blob)
        .unwrap_or_default();
    let exif_offset = write_sub_ifd(enc, &decomposed.exif)?;
    let gps_offset = write_sub_ifd(enc, &decomposed.gps)?;
    write_image(enc, pixels, config, cancel, |dir| {
        if let Some(icc) = meta.icc.as_deref() {
            write_icc_profile(dir, icc)?;
        }
        if let Some(xmp) = meta.xmp.as_deref() {
            // XMP is carried in tag 700 as a byte (UNDEFINED/BYTE) array.
            dir.write_tag(Tag::Unknown(700), xmp)
                .map_err(|e| at!(TiffError::from_tiff(e)))?;
        }
        write_orientation(dir, meta.orientation)?;
        // The blob's IFD0 descriptive tags (Make/Model/Copyright/DateTime/…)
        // belong in the output IFD0, alongside the structural tags above.
        for entry in &decomposed.ifd0 {
            write_exif_entry(dir, entry)?;
        }
        if let Some(off) = exif_offset {
            let off = K::convert_offset(off).map_err(|e| at!(TiffError::from_tiff(e)))?;
            dir.write_tag(Tag::ExifDirectory, off)
                .map_err(|e| at!(TiffError::from_tiff(e)))?;
        }
        if let Some(off) = gps_offset {
            let off = K::convert_offset(off).map_err(|e| at!(TiffError::from_tiff(e)))?;
            dir.write_tag(Tag::GpsDirectory, off)
                .map_err(|e| at!(TiffError::from_tiff(e)))?;
        }
        Ok(())
    })
}

/// The EXIF blob decomposed into the output TIFF's native IFDs.
///
/// A `zencodec` EXIF blob is itself a mini-TIFF: a header → IFD0 (baseline +
/// descriptive camera tags) → an EXIF sub-IFD via IFD0 tag 0x8769 (the real EXIF
/// tags) → optionally a GPS sub-IFD via IFD0 tag 0x8825. We walk the whole tree
/// and route each level to where it belongs in the output TIFF:
/// - `ifd0`: descriptive IFD0 tags (Make/Model/Copyright/DateTime/…) → output IFD0
/// - `exif`: the EXIF sub-IFD's tags → native EXIF sub-IFD (tag 34665)
/// - `gps`: the GPS sub-IFD's tags → native GPS sub-IFD (tag 34853)
///
/// A TIFF-origin round-trip blob has its EXIF tags flattened directly into IFD0
/// (no 0x8769 pointer, as the decode side re-serializes only the EXIF sub-IFD);
/// those non-descriptive IFD0 tags are routed to `exif` so they still land in the
/// native EXIF sub-IFD. Structural/baseline tags and IFD-pointer tags are dropped
/// — they are reconstructed by the encoder, never copied.
#[cfg(feature = "zencodec")]
#[derive(Default)]
struct DecomposedExif {
    ifd0: Vec<ExifEntry>,
    exif: Vec<ExifEntry>,
    gps: Vec<ExifEntry>,
}

/// Decompose an embedded EXIF blob (a standalone little/big-endian TIFF) into the
/// output TIFF's native IFDs. A malformed blob decomposes to all-empty (skipped,
/// never fatal) — every read is endian-aware and bounds-checked.
#[cfg(feature = "zencodec")]
fn decompose_exif_blob(blob: &[u8]) -> DecomposedExif {
    let mut out = DecomposedExif::default();
    let Some((le, ifd0_off)) = parse_tiff_header(blob) else {
        return out;
    };
    let Some(ifd0) = parse_ifd_at(blob, le, ifd0_off) else {
        return out;
    };

    for entry in ifd0 {
        match entry.tag {
            // IFD-pointer tags: follow the offset into the sub-IFD. Their value
            // is a LONG/SHORT offset relative to the blob; the pointer itself is
            // reconstructed by the encoder, never copied verbatim.
            0x8769 => {
                if let Some(sub) = follow_ifd_pointer(blob, le, &entry) {
                    // `extend` (not assign) so any flattened IFD0 EXIF tags routed
                    // to `out.exif` by the catch-all below are preserved too.
                    out.exif.extend(sub);
                }
            }
            0x8825 => {
                if let Some(sub) = follow_ifd_pointer(blob, le, &entry) {
                    out.gps.extend(sub);
                }
            }
            // Interoperability pointer: no native carrier here, and its offset
            // is blob-relative — drop it (do not emit a dangling pointer).
            0xA005 => {}
            // Baseline/structural tags the encoder sets itself: drop.
            tag if is_structural_tag(tag) => {}
            // Descriptive IFD0 tags (camera identity, dates, rights, …) → IFD0.
            tag if is_ifd0_descriptive_tag(tag) => out.ifd0.push(entry),
            // Anything else in IFD0 is treated as flattened EXIF content (the
            // TIFF round-trip shape) and routed to the native EXIF sub-IFD.
            _ => out.exif.push(entry),
        }
    }
    out
}

/// Follow an IFD-pointer entry (0x8769 / 0x8825): read its value as the sub-IFD's
/// offset into the blob and parse that sub-IFD. Returns `None` if the offset is
/// missing, the type is unexpected, or the sub-IFD is malformed.
#[cfg(feature = "zencodec")]
fn follow_ifd_pointer(blob: &[u8], le: bool, entry: &ExifEntry) -> Option<Vec<ExifEntry>> {
    // Pointer value is a single LONG (4) or SHORT (3) offset.
    let off = match entry.field_type {
        4 if entry.bytes.len() >= 4 => {
            let a = [
                entry.bytes[0],
                entry.bytes[1],
                entry.bytes[2],
                entry.bytes[3],
            ];
            if le {
                u32::from_le_bytes(a)
            } else {
                u32::from_be_bytes(a)
            }
        }
        3 if entry.bytes.len() >= 2 => {
            let a = [entry.bytes[0], entry.bytes[1]];
            let v = if le {
                u16::from_le_bytes(a)
            } else {
                u16::from_be_bytes(a)
            };
            u32::from(v)
        }
        _ => return None,
    };
    parse_ifd_at(blob, le, off as usize)
}

/// One parsed EXIF IFD entry: tag id, TIFF field type, element count, the raw
/// value bytes (in the blob's byte order, exactly `type_size * count` long), and
/// whether that byte order is little-endian (so the writer can decode them).
#[cfg(feature = "zencodec")]
struct ExifEntry {
    tag: u16,
    field_type: u16,
    count: u32,
    /// Raw value bytes in source byte order (already gathered from inline-or-offset).
    bytes: Vec<u8>,
    /// Source byte order of `bytes`: `true` = little-endian.
    le: bool,
}

/// Byte size of a TIFF field type, or `None` for types we don't carry.
#[cfg(feature = "zencodec")]
fn tiff_type_size(field_type: u16) -> Option<usize> {
    Some(match field_type {
        1 | 2 | 6 | 7 => 1, // BYTE, ASCII, SBYTE, UNDEFINED
        3 | 8 => 2,         // SHORT, SSHORT
        4 | 9 | 11 => 4,    // LONG, SLONG, FLOAT
        5 | 10 | 12 => 8,   // RATIONAL, SRATIONAL, DOUBLE
        _ => return None,
    })
}

/// Validate the TIFF header of a standalone EXIF blob, returning
/// `(little_endian, ifd0_offset)`. `None` if the header is malformed.
#[cfg(feature = "zencodec")]
fn parse_tiff_header(blob: &[u8]) -> Option<(bool, usize)> {
    if blob.len() < 8 {
        return None;
    }
    let le = match &blob[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let magic = if le {
        u16::from_le_bytes([blob[2], blob[3]])
    } else {
        u16::from_be_bytes([blob[2], blob[3]])
    };
    if magic != 42 {
        return None;
    }
    let ifd0_off = if le {
        u32::from_le_bytes([blob[4], blob[5], blob[6], blob[7]])
    } else {
        u32::from_be_bytes([blob[4], blob[5], blob[6], blob[7]])
    };
    Some((le, ifd0_off as usize))
}

/// Parse the entries of a single IFD at `ifd_off` within a standalone EXIF/TIFF
/// blob, gathering each value from inline-or-offset storage. Same 12-byte entry
/// format for IFD0 and every sub-IFD. Returns `None` if the directory header is
/// out of bounds; individual unreadable/dangling entries are skipped.
#[cfg(feature = "zencodec")]
fn parse_ifd_at(blob: &[u8], le: bool, ifd_off: usize) -> Option<Vec<ExifEntry>> {
    let r16 = |b: &[u8]| -> u16 {
        let a = [b[0], b[1]];
        if le {
            u16::from_le_bytes(a)
        } else {
            u16::from_be_bytes(a)
        }
    };
    let r32 = |b: &[u8]| -> u32 {
        let a = [b[0], b[1], b[2], b[3]];
        if le {
            u32::from_le_bytes(a)
        } else {
            u32::from_be_bytes(a)
        }
    };

    let count_end = ifd_off.checked_add(2)?;
    if count_end > blob.len() {
        return None;
    }
    let n = r16(&blob[ifd_off..count_end]) as usize;
    let entries_end = count_end.checked_add(n.checked_mul(12)?)?;
    if entries_end > blob.len() {
        return None;
    }

    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let base = count_end + i * 12;
        let tag = r16(&blob[base..base + 2]);
        let field_type = r16(&blob[base + 2..base + 4]);
        let count = r32(&blob[base + 4..base + 8]);
        // IFD-pointer tags (0x8769/0x8825/0xA005) are LONG and so are kept here
        // like any other entry; the caller decides whether to follow them.
        let Some(tsize) = tiff_type_size(field_type) else {
            continue; // unknown type — skip this entry
        };
        let Some(total) = tsize.checked_mul(count as usize) else {
            continue;
        };
        let value_field = &blob[base + 8..base + 12];
        let bytes = if total <= 4 {
            value_field[..total].to_vec()
        } else {
            let off = r32(value_field) as usize;
            let Some(end) = off.checked_add(total) else {
                continue;
            };
            if end > blob.len() {
                continue; // dangling offset — skip rather than emit garbage
            }
            blob[off..end].to_vec()
        };
        out.push(ExifEntry {
            tag,
            field_type,
            count,
            bytes,
            le,
        });
    }
    Some(out)
}

/// Write a list of parsed EXIF entries into a fresh, unchained sub-IFD. Returns
/// the offset of the written sub-IFD (for an IFD0 pointer tag), or `None` if
/// nothing usable was written (so no dangling pointer is emitted).
#[track_caller]
#[cfg(feature = "zencodec")]
fn write_sub_ifd<W: std::io::Write + std::io::Seek, K: tiff::encoder::TiffKind>(
    enc: &mut tiff::encoder::TiffEncoder<W, K>,
    entries: &[ExifEntry],
) -> Result<Option<u64>> {
    if entries.is_empty() {
        return Ok(None);
    }

    let mut dir = enc
        .extra_directory()
        .map_err(|e| at!(TiffError::from_tiff(e)))?;
    let mut wrote_any = false;
    for entry in entries {
        if write_exif_entry(&mut dir, entry)? {
            wrote_any = true;
        }
    }

    if !wrote_any {
        // Nothing usable was carried — finish the (empty) directory and don't
        // point at it. The flushed empty IFD is harmless and never referenced.
        let _ = dir.finish_with_offsets();
        return Ok(None);
    }

    let offset = dir
        .finish_with_offsets()
        .map_err(|e| at!(TiffError::from_tiff(e)))?;
    // `offset.offset: K::OffsetType` is `u32`/`u64`; widen to `u64` for storage,
    // re-narrowed via `K::convert_offset` when written as an IFD0 pointer tag.
    Ok(Some(offset.offset.into()))
}

/// Baseline image-structure tags: describe the blob's own (dummy) image, not
/// metadata content. The encoder sets the real ones from the actual image, so
/// these are dropped from the carried metadata.
#[cfg(feature = "zencodec")]
fn is_structural_tag(tag: u16) -> bool {
    matches!(
        tag,
        0x0100  // ImageWidth
            | 0x0101 // ImageLength
            | 0x0102 // BitsPerSample
            | 0x0103 // Compression
            | 0x0106 // PhotometricInterpretation
            | 0x0111 // StripOffsets
            | 0x0112 // Orientation (carried separately via meta.orientation)
            | 0x0115 // SamplesPerPixel
            | 0x0116 // RowsPerStrip
            | 0x0117 // StripByteCounts
            | 0x011A // XResolution
            | 0x011B // YResolution
            | 0x0128 // ResolutionUnit
            | 0x011C // PlanarConfiguration
    )
}

/// Whether a tag is a descriptive IFD0 (0th-IFD) tag that belongs in the output
/// IFD0 rather than the EXIF sub-IFD. These are the standard TIFF/EXIF-2.3 0th-IFD
/// descriptive tags (camera identity, dates, rights, free-text). Everything else
/// found in the blob's IFD0 is treated as flattened EXIF content (the round-trip
/// shape) and routed to the native EXIF sub-IFD.
#[cfg(feature = "zencodec")]
fn is_ifd0_descriptive_tag(tag: u16) -> bool {
    matches!(
        tag,
        0x010D  // DocumentName
            | 0x010E // ImageDescription
            | 0x010F // Make
            | 0x0110 // Model
            | 0x0131 // Software
            | 0x0132 // DateTime
            | 0x013B // Artist
            | 0x013C // HostComputer
            | 0x8298 // Copyright
            | 0x02BC // XMP packet (XML) — descriptive, IFD0-level
    )
}

/// Write one parsed EXIF entry into the sub-IFD directory, decoding its raw bytes
/// (source byte order) into typed values and writing them via `write_tag` (which
/// re-encodes to the output file's byte order). Returns `true` if a tag was
/// written, `false` if the type/count was unsupported or malformed.
/// Write the ICC profile (tag 34675) with field type UNDEFINED, which ICC.1
/// Annex B requires; `write_tag` with a byte slice would type it BYTE.
fn write_icc_profile<W: std::io::Write + std::io::Seek, K: tiff::encoder::TiffKind>(
    dir: &mut tiff::encoder::DirectoryEncoder<'_, W, K>,
    icc: &[u8],
) -> Result<()> {
    use tiff::tags::{Tag, Type};
    let entry = dir
        .write_entry_bytes(Type::UNDEFINED, icc)
        .map_err(|e| at!(TiffError::from_tiff(e)))?;
    dir.extend_from(&[(Tag::IccProfile, entry)].into_iter().collect());
    Ok(())
}

#[track_caller]
#[cfg(feature = "zencodec")]
fn write_exif_entry<W: std::io::Write + std::io::Seek, K: tiff::encoder::TiffKind>(
    dir: &mut tiff::encoder::DirectoryEncoder<'_, W, K>,
    entry: &ExifEntry,
) -> Result<bool> {
    use tiff::encoder::{Rational, SRational};
    use tiff::tags::Tag;

    let tag = Tag::from_u16_exhaustive(entry.tag);
    let le = entry.le;
    let n = entry.count as usize;

    macro_rules! write_scalar_list {
        ($read:expr, $ty:ty) => {{
            let step = core::mem::size_of::<$ty>();
            // Bound by the bytes actually present BEFORE reserving `n`
            // elements — `n` is the untrusted IFD count (zenextras#3).
            if entry.bytes.len() < n * step {
                return Ok(false);
            }
            let mut out: Vec<$ty> = Vec::with_capacity(n);
            for k in 0..n {
                out.push($read(&entry.bytes[k * step..k * step + step]));
            }
            dir.write_tag(tag, &out[..])
                .map_err(|e| at!(TiffError::from_tiff(e)))?;
            true
        }};
    }

    let r_u16 = |b: &[u8]| {
        let a = [b[0], b[1]];
        if le {
            u16::from_le_bytes(a)
        } else {
            u16::from_be_bytes(a)
        }
    };
    let r_i16 = |b: &[u8]| r_u16(b) as i16;
    let r_u32 = |b: &[u8]| {
        let a = [b[0], b[1], b[2], b[3]];
        if le {
            u32::from_le_bytes(a)
        } else {
            u32::from_be_bytes(a)
        }
    };
    let r_i32 = |b: &[u8]| r_u32(b) as i32;
    let r_f32 = |b: &[u8]| f32::from_bits(r_u32(b));
    let r_f64 = |b: &[u8]| {
        let mut a = [0u8; 8];
        a.copy_from_slice(&b[..8]);
        if le {
            f64::from_le_bytes(a)
        } else {
            f64::from_be_bytes(a)
        }
    };

    let wrote = match entry.field_type {
        // BYTE (1) / UNDEFINED (7) → raw byte array.
        //
        // RESIDUAL: `tiff 0.11.3`'s `write_tag` has no raw-UNDEFINED constructor,
        // so an UNDEFINED entry is written with the BYTE (1) type code. The value
        // bytes are byte-for-byte identical; only the field-type code differs
        // (7 → 1). Fixing this would require an image-tiff change (out of scope:
        // zentiff uses crates.io `tiff = "0.11.3"`), so this divergence is left
        // documented rather than patched.
        1 | 7 => {
            if entry.bytes.len() < n {
                return Ok(false);
            }
            dir.write_tag(tag, &entry.bytes[..n])
                .map_err(|e| at!(TiffError::from_tiff(e)))?;
            true
        }
        // SBYTE.
        6 => {
            if entry.bytes.len() < n {
                return Ok(false);
            }
            let out: Vec<i8> = entry.bytes[..n].iter().map(|&b| b as i8).collect();
            dir.write_tag(tag, &out[..])
                .map_err(|e| at!(TiffError::from_tiff(e)))?;
            true
        }
        // ASCII → trim the trailing NUL(s) and write as a string.
        2 => {
            let s = ascii_from_bytes(&entry.bytes);
            dir.write_tag(tag, s.as_str())
                .map_err(|e| at!(TiffError::from_tiff(e)))?;
            true
        }
        3 => write_scalar_list!(r_u16, u16),
        8 => write_scalar_list!(r_i16, i16),
        4 => write_scalar_list!(r_u32, u32),
        9 => write_scalar_list!(r_i32, i32),
        11 => write_scalar_list!(r_f32, f32),
        12 => write_scalar_list!(r_f64, f64),
        // RATIONAL.
        5 => {
            if entry.bytes.len() < n * 8 {
                return Ok(false);
            }
            let out: Vec<Rational> = (0..n)
                .map(|k| Rational {
                    n: r_u32(&entry.bytes[k * 8..k * 8 + 4]),
                    d: r_u32(&entry.bytes[k * 8 + 4..k * 8 + 8]),
                })
                .collect();
            dir.write_tag(tag, &out[..])
                .map_err(|e| at!(TiffError::from_tiff(e)))?;
            true
        }
        // SRATIONAL.
        10 => {
            if entry.bytes.len() < n * 8 {
                return Ok(false);
            }
            let out: Vec<SRational> = (0..n)
                .map(|k| SRational {
                    n: r_i32(&entry.bytes[k * 8..k * 8 + 4]),
                    d: r_i32(&entry.bytes[k * 8 + 4..k * 8 + 8]),
                })
                .collect();
            dir.write_tag(tag, &out[..])
                .map_err(|e| at!(TiffError::from_tiff(e)))?;
            true
        }
        _ => false,
    };
    Ok(wrote)
}

/// Convert ASCII tag bytes (NUL-terminated, possibly NUL-padded) into a `String`,
/// dropping a single trailing NUL and any interior NULs (defensive — EXIF ASCII
/// is single-string).
#[cfg(feature = "zencodec")]
fn ascii_from_bytes(bytes: &[u8]) -> alloc::string::String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    alloc::string::String::from_utf8_lossy(&bytes[..end]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config() {
        let config = TiffEncodeConfig::default();
        assert_eq!(config.compression, Compression::Lzw);
        assert_eq!(config.predictor, Predictor::Horizontal);
        assert!(!config.big_tiff);
    }

    #[test]
    fn builder_chain() {
        let config = TiffEncodeConfig::new()
            .with_compression(Compression::Deflate)
            .with_predictor(Predictor::None)
            .with_big_tiff(true);
        assert_eq!(config.compression, Compression::Deflate);
        assert_eq!(config.predictor, Predictor::None);
        assert!(config.big_tiff);
    }

    /// ICC.1 Annex B: the ICC profile tag has field type UNDEFINED (7).
    #[test]
    #[cfg(feature = "zencodec")]
    fn icc_profile_is_written_as_undefined() {
        let icc = vec![0u8, 0, 2, 12, b'a', b'c', b's', b'p', 1, 2, 3, 4];
        let meta = TiffEncodeMeta {
            icc: Some(icc.clone()),
            ..Default::default()
        };
        let buf = zenpixels::PixelBuf::from_typed(vec![7u8; 3 * 4], 2, 2, PixelFormat::RGB8_SRGB)
            .unwrap();
        for big_tiff in [false, true] {
            let config = TiffEncodeConfig::default().with_big_tiff(big_tiff);
            let data = encode_with_meta(
                &buf.as_view(),
                &config,
                &meta,
                &enough::Unstoppable,
                Output::default(),
            )
            .unwrap();
            let mut decoder = tiff::decoder::Decoder::open(std::io::Cursor::new(data)).unwrap();
            decoder.next_image().unwrap();
            let mut ifd = decoder.current_ifd();
            let entry = ifd
                .directory()
                .get(tiff::tags::Tag::IccProfile)
                .cloned()
                .unwrap();
            assert_eq!(entry.field_type(), tiff::tags::Type::UNDEFINED);
            let value = ifd.find_tag(tiff::tags::Tag::IccProfile).unwrap().unwrap();
            assert_eq!(value.into_u8_vec().unwrap(), icc);
        }
    }
}
