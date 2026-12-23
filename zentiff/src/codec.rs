//! zencodec trait implementations for zentiff.
//!
//! Provides `TiffEncoderCodecConfig` / `TiffDecoderCodecConfig` for integration
//! with the zencodec trait hierarchy.
//!
//! Feature-gated behind `zencodec`.

use alloc::borrow::Cow;
use alloc::vec::Vec;
use enough::Stop;
use zencodec::color::{IccDisposition, resolve_color_emit};
use zencodec::decode::ColorAuthority;
use zencodec::decode::{DecodeCapabilities, DecodeOutput, DecodePolicy, OutputInfo};
use zencodec::encode::{
    DecodeComplexity, DecodeComplexityError, DecodeComplexityOption, Effort, EffortError,
    EffortSupport, EncodeCapabilities, EncodeOutput, EncodeParams, EncodeParamsError, EncodePolicy,
    OperatingPoint,
};
use zencodec::estimate::ImageCharacteristics;
use zencodec::{
    Cicp, CodecError, ColorEmitPolicy, ImageFormat, ImageInfo, ImageSequence, Metadata,
    Orientation, OrientationHint, Resolution, ResolutionUnit, ResourceLimits, SourceColor,
};
use zenpixels::{ChannelOrder, PixelFormat, PixelView, SampleType};

use whereat::At;
#[allow(unused_imports)]
use whereat::at;

use crate::alloc_util::AllocPref;
use crate::decode::pixel_spec;
use crate::error::TiffError;
use crate::{TiffDecodeConfig, TiffEncodeConfig, TiffInfo};

mod operating_point;
pub use operating_point::TiffCustomParams;
use operating_point::TiffEncodingOptions;

/// Lower the public zencodec [`AllocPreference`](zencodec::resources::AllocPreference) onto
/// the crate-internal [`AllocPref`], keeping the decode core free of any
/// `zencodec` dependency. The `#[non_exhaustive]` fall-through maps any future
/// zencodec variant to [`AllocPref::CodecDefault`] (existing behavior).
fn alloc_pref_from_zencodec(pref: zencodec::resources::AllocPreference) -> AllocPref {
    match pref {
        zencodec::resources::AllocPreference::Fallible => AllocPref::Fallible,
        zencodec::resources::AllocPreference::Infallible => AllocPref::Infallible,
        _ => AllocPref::CodecDefault,
    }
}

// ══════════════════════════════════════════════════════════════════════
// Source encoding details
// ══════════════════════════════════════════════════════════════════════

/// Source encoding details for TIFF (always lossless).
#[derive(Debug, Clone, Copy)]
pub struct TiffSourceEncoding;

impl zencodec::decode::SourceEncodingDetails for TiffSourceEncoding {
    fn source_generic_quality(&self) -> Option<f32> {
        None
    }

    fn is_lossless(&self) -> bool {
        true
    }
}

// ══════════════════════════════════════════════════════════════════════
// Capabilities and descriptors
// ══════════════════════════════════════════════════════════════════════

static TIFF_ENCODE_CAPS: EncodeCapabilities = EncodeCapabilities::new()
    .with_lossless(true)
    .with_stop(true)
    .with_native_gray(true)
    .with_native_16bit(true)
    .with_native_f32(true)
    .with_native_alpha(true)
    // Metadata carriers TIFF can embed on encode (tags 34675 / 34665 / 700).
    // No CICP carrier: TIFF has no standardized CICP/nclx box, so `cicp` stays
    // false and a CICP-only source is lowered to a synthesized ICC instead.
    .with_icc(true)
    .with_exif(true)
    .with_xmp(true)
    .with_enforces_max_pixels(true);

static TIFF_DECODE_CAPS: DecodeCapabilities = DecodeCapabilities::new()
    .with_incremental(true)
    .with_cheap_probe(true)
    .with_icc(true)
    .with_exif(true)
    .with_xmp(true)
    .with_stop(true)
    .with_native_gray(true)
    .with_native_16bit(true)
    .with_native_f32(true)
    .with_native_alpha(true)
    .with_hdr(true)
    // Multi-page TIFF: decode reports `ImageSequence::Multi` for >1 IFD.
    .with_multi_image(true)
    .with_enforces_max_pixels(true)
    .with_enforces_max_memory(true)
    .with_inventory(cfg!(feature = "inventory"));

// Preserve the preferred display formats first. The remaining native
// layouts use the same unknown transfer as the decoded raster.
macro_rules! native_formats {
    ($($preferred:expr),* $(,)?) => {
        native_formats!(@complete [$($preferred,)*] I8, I16, I32, I64, U32, U64, F16, F64)
    };
    (@complete [$($preferred:expr,)*] $($sample:ident),*) => {
        &[
            $($preferred,)*
            pixel_spec(ChannelOrder::Cmyk, SampleType::U8),
            pixel_spec(ChannelOrder::Cmyka, SampleType::U8),
            pixel_spec(ChannelOrder::Cmyk, SampleType::U16),
            pixel_spec(ChannelOrder::Cmyka, SampleType::U16),
            pixel_spec(ChannelOrder::Cmyk, SampleType::F32),
            pixel_spec(ChannelOrder::Cmyka, SampleType::F32),
            $(
                pixel_spec(ChannelOrder::Gray, SampleType::$sample),
                pixel_spec(ChannelOrder::GrayAlpha, SampleType::$sample),
                pixel_spec(ChannelOrder::Rgb, SampleType::$sample),
                pixel_spec(ChannelOrder::Rgba, SampleType::$sample),
                pixel_spec(ChannelOrder::Cmyk, SampleType::$sample),
                pixel_spec(ChannelOrder::Cmyka, SampleType::$sample),
            )*
        ]
    };
}

static TIFF_ENCODE_DESCRIPTORS: &[PixelFormat] = native_formats![
    PixelFormat::RGB8_SRGB,
    PixelFormat::RGBA8_SRGB,
    PixelFormat::GRAY8_SRGB,
    PixelFormat::RGB16_SRGB,
    PixelFormat::RGBA16_SRGB,
    PixelFormat::GRAY16_SRGB,
    PixelFormat::RGBF32_LINEAR,
    PixelFormat::RGBAF32_LINEAR,
    PixelFormat::GRAYF32_LINEAR,
    PixelFormat::GRAYA8_SRGB,
    zenpixels::PixelFormat::new_const(
        zenpixels::SampleLayout::new(
            zenpixels::SampleType::U16,
            zenpixels::ChannelOrder::GrayAlpha,
        ),
        zenpixels::ColorSpace::gray(
            zenpixels::Transfer::Srgb,
            zenpixels::SignalRange::Full,
            zenpixels::AlphaMode::Straight,
            None,
        ),
    ),
    zenpixels::PixelFormat::new_const(
        zenpixels::SampleLayout::new(
            zenpixels::SampleType::F32,
            zenpixels::ChannelOrder::GrayAlpha,
        ),
        zenpixels::ColorSpace::gray(
            zenpixels::Transfer::Linear,
            zenpixels::SignalRange::Full,
            zenpixels::AlphaMode::Straight,
            None,
        ),
    ),
];

/// Pixel formats the TIFF decoder can output.
///
/// Source-specific packing and ICC profiles are reported by output_info.
static TIFF_DECODE_DESCRIPTORS: &[PixelFormat] = native_formats![
    pixel_spec(ChannelOrder::Rgb, SampleType::U8),
    pixel_spec(ChannelOrder::Rgba, SampleType::U8),
    pixel_spec(ChannelOrder::Gray, SampleType::U8),
    pixel_spec(ChannelOrder::Rgb, SampleType::U16),
    pixel_spec(ChannelOrder::Rgba, SampleType::U16),
    pixel_spec(ChannelOrder::Gray, SampleType::U16),
    pixel_spec(ChannelOrder::Rgb, SampleType::F32),
    pixel_spec(ChannelOrder::Rgba, SampleType::F32),
    pixel_spec(ChannelOrder::Gray, SampleType::F32),
    pixel_spec(ChannelOrder::GrayAlpha, SampleType::U8),
    pixel_spec(ChannelOrder::GrayAlpha, SampleType::U16),
    pixel_spec(ChannelOrder::GrayAlpha, SampleType::F32),
];

// ══════════════════════════════════════════════════════════════════════
// Encode: TiffEncoderCodecConfig → TiffEncodeJob → TiffCodecEncoder
// ══════════════════════════════════════════════════════════════════════

// ── TiffEncoderCodecConfig ────────────────────────────────────────────

/// Encoding configuration for TIFF via zencodec traits.
///
/// Wraps [`TiffEncodeConfig`] and implements [`zencodec::encode::EncoderConfig`].
/// TIFF is always lossless. Effort selects among compiled compression methods.
/// The fastest decode profile limits output to uncompressed or PackBits strips.
///
/// The normalized effort stops are 0, 1/3, 2/3, and 1 for uncompressed, PackBits,
/// LZW, and balanced Deflate. Their codec-specific integer tiers are 0 through
/// 3, in the same order. LZW and Deflate require their respective features.
#[derive(Clone, Debug)]
pub struct TiffEncoderCodecConfig {
    inner: TiffEncodeConfig,
    options: TiffEncodingOptions,
}

impl Default for TiffEncoderCodecConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl TiffEncoderCodecConfig {
    /// Create a TIFF encoder with horizontal prediction and the best available
    /// default: LZW, otherwise Deflate, otherwise uncompressed.
    pub fn new() -> Self {
        Self::from_config(
            TiffEncodeConfig::default().with_compression(operating_point::DEFAULT_COMPRESSION),
        )
    }

    /// Create from an existing [`TiffEncodeConfig`].
    pub fn from_config(config: TiffEncodeConfig) -> Self {
        Self {
            inner: config,
            options: TiffEncodingOptions::default(),
        }
    }

    /// Access the native defaults. Checked params are applied on top of these
    /// defaults. Resolve an operating point to inspect their combined effect.
    pub fn inner(&self) -> &TiffEncodeConfig {
        &self.inner
    }

    /// Mutably access the native defaults used when checked params leave an axis unset.
    pub fn inner_mut(&mut self) -> &mut TiffEncodeConfig {
        &mut self.inner
    }
}

impl zencodec::encode::EncoderConfig for TiffEncoderCodecConfig {
    type Error = At<CodecError>;
    type Job = TiffEncodeJob;

    fn format() -> ImageFormat {
        ImageFormat::Tiff
    }

    fn supported_pixel_formats() -> &'static [PixelFormat] {
        TIFF_ENCODE_DESCRIPTORS
    }

    fn capabilities() -> &'static EncodeCapabilities {
        &TIFF_ENCODE_CAPS
    }

    fn resolved_target_fidelity(&self) -> Option<zencodec::encode::Fidelity> {
        Some(zencodec::encode::Fidelity::Lossless)
    }

    fn try_with_effort(self, effort: Effort) -> Result<Self, EffortError> {
        self.with_checked_effort(effort)
    }

    fn effort(&self) -> Option<Effort> {
        self.options.effort
    }

    fn supported_efforts(&self) -> EffortSupport {
        self.effort_support()
    }

    fn try_with_decode_complexity(
        self,
        complexity: DecodeComplexity,
    ) -> Result<Self, DecodeComplexityError> {
        self.with_checked_decode_complexity(complexity)
    }

    fn decode_complexity(&self) -> Option<DecodeComplexity> {
        self.options.requested_decode_complexity()
    }

    fn supported_decode_complexities(&self) -> Cow<'static, [DecodeComplexityOption]> {
        self.decode_options()
    }

    fn try_with_params(self, params: &EncodeParams) -> Result<Self, EncodeParamsError> {
        self.configure(params)
    }

    fn try_resolve_operating_point(
        &self,
        image: &ImageCharacteristics,
    ) -> Result<OperatingPoint, EncodeParamsError> {
        self.operating_point(image)
    }

    fn try_resolve_operating_point_with(
        &self,
        params: &EncodeParams,
        image: &ImageCharacteristics,
    ) -> Result<OperatingPoint, EncodeParamsError> {
        self.clone().configure(params)?.operating_point(image)
    }

    /// Uncalibrated structural estimate (no heaptrack model yet).
    ///
    /// TIFF encode is single-threaded: it buffers the full input image, emits an
    /// output buffer (~input bytes for uncompressed; smaller for deflate/lzw/
    /// packbits), plus a small (~1 MB) per-strip predictor/compress scratch.
    /// When LZW compression is selected, the underlying LZW stream encoder
    /// allocates an additional 16 MiB output scratch buffer per strip (one live
    /// at a time). Peak is therefore roughly `input + output + scratch` plus
    /// `LZW_STREAM_SCRATCH` for LZW. The throughput constant is a rough
    /// structural guess, not a measured model.
    fn estimate_encode_resources(
        &self,
        image: &zencodec::estimate::ImageCharacteristics,
        compute: &zencodec::estimate::ComputeEnvironment,
    ) -> zencodec::estimate::ResourceEstimate {
        use zencodec::estimate::{ResourceEstimate, ThreadingInformation};

        // The LZW writer opens a weezl stream with a 16 MiB output scratch
        // buffer for each strip. One such buffer lives at a time.
        const LZW_STREAM_SCRATCH: u64 = 16 << 20;

        let input = image.uncompressed_frame_bytes();
        let scratch = 1u64 << 20;
        // input + ~output + scratch
        let base = input.saturating_add(input).saturating_add(scratch);
        let compression = self
            .resolved_config(image, |_| {})
            .map(|cfg| cfg.compression)
            .unwrap_or(self.inner.compression);
        let lzw_scratch = if compression == crate::Compression::Lzw {
            LZW_STREAM_SCRATCH
        } else {
            0
        };
        let typ = base.saturating_add(lzw_scratch);
        let peak_max = base.saturating_mul(2).saturating_add(lzw_scratch);
        // ~200 Mpix/s rough (uncalibrated, structural)
        let time_ms = (image.pixels() as f64 / 200_000.0) as f32;
        ResourceEstimate::new(typ, time_ms as u64)
            .with_peak_memory_bytes_max(peak_max)
            .with_threading(ThreadingInformation::SERIAL)
            .at_cores(compute.cores())
    }

    fn job(self) -> TiffEncodeJob {
        TiffEncodeJob {
            config: self,
            pulse: zencodec::SharedPulse::default(),
            limits: None,
            metadata: None,
            require_metadata: false,
            policy: EncodePolicy::none(),
        }
    }
}

// ── TiffEncodeJob ─────────────────────────────────────────────────────

/// Per-operation TIFF encode job.
pub struct TiffEncodeJob {
    config: TiffEncoderCodecConfig,
    pulse: zencodec::SharedPulse,
    limits: Option<ResourceLimits>,
    metadata: Option<Metadata>,
    require_metadata: bool,
    policy: EncodePolicy,
}

impl zencodec::encode::EncodeJob for TiffEncodeJob {
    type Error = At<CodecError>;
    type Enc = TiffCodecEncoder;
    type RowEnc = zencodec::encode::Unsupported<Self::Error>;
    type AnimationFrameEnc = zencodec::encode::Unsupported<Self::Error>;

    fn with_pulse(mut self, pulse: zencodec::SharedPulse) -> Self {
        self.pulse = pulse;
        self
    }

    fn try_set_policy(
        &mut self,
        policy: EncodePolicy,
    ) -> Result<(), zencodec::UnsupportedOperation> {
        let mut admitted = EncodePolicy::none();
        admitted.color = policy.color;
        if admitted != policy {
            return Err(zencodec::UnsupportedOperation::EncodePolicy);
        }
        self.policy = policy;
        Ok(())
    }

    fn with_unfiltered_metadata(mut self, meta: Metadata) -> Self {
        if !self.require_metadata {
            self.metadata = Some(meta);
        }
        self
    }

    fn try_set_metadata_policy(
        &mut self,
        meta: Metadata,
        policy: zencodec::MetadataPolicy,
    ) -> Result<(), zencodec::encode::BoxedError> {
        let retained = zenmeta::metadata::filter(&meta, &policy);
        // TIFF stores ICC, XMP and orientation directly. Its EXIF translation
        // may rewrite entries and it has no native carrier for the other fields.
        if retained.exif.is_some()
            || retained.cicp.is_some()
            || retained.content_light_level.is_some()
            || retained.mastering_display.is_some()
            || retained.diffuse_white.is_some()
        {
            return Err(Box::new(zencodec::UnsupportedOperation::MetadataRetention));
        }
        self.metadata = Some(retained);
        self.require_metadata = true;
        Ok(())
    }

    fn with_limits(mut self, limits: ResourceLimits) -> Self {
        self.limits = Some(limits);
        self
    }

    fn encoder(self) -> Result<TiffCodecEncoder, At<CodecError>> {
        Ok(TiffCodecEncoder {
            config: self.config,
            pulse: self.pulse,
            limits: self.limits,
            metadata: self.metadata,
            require_metadata: self.require_metadata,
            policy: self.policy,
        })
    }

    fn resource_limits(&self) -> Option<ResourceLimits> {
        self.limits
    }

    fn row_encoder(
        self,
        _declaration: &zencodec::encode::EncodeDeclaration,
    ) -> Result<Self::RowEnc, Self::Error> {
        Err(CodecError::of(at!(TiffError::from(
            zencodec::UnsupportedOperation::RowLevelEncode,
        ))))
    }

    fn animation_frame_encoder(self) -> Result<Self::AnimationFrameEnc, Self::Error> {
        Err(CodecError::of(at!(TiffError::from(
            zencodec::UnsupportedOperation::AnimationEncode,
        ))))
    }
}

// ── TiffCodecEncoder ──────────────────────────────────────────────────

/// Single-image TIFF encoder implementing [`zencodec::encode::Encoder`].
pub struct TiffCodecEncoder {
    config: TiffEncoderCodecConfig,
    pulse: zencodec::SharedPulse,
    limits: Option<ResourceLimits>,
    metadata: Option<Metadata>,
    require_metadata: bool,
    policy: EncodePolicy,
}

impl TiffCodecEncoder {
    /// Enforce the configured [`ResourceLimits`] against the pixels to encode.
    ///
    /// Uses the typed [`zencodec::LimitExceeded`] (rather than a stringified
    /// message) so the specific [`LimitKind`](zencodec::errors::LimitKind) survives into
    /// the error's [`ErrorCategory`](zencodec::ErrorCategory) — this helper lives
    /// in the `zencodec`-gated `codec` module, so the typed cause is always
    /// available here (contrast the native, zencodec-independent decode core's
    /// coarser `TiffError::LimitExceeded(String)`).
    fn check_limits(&self, pixels: &PixelView<'_>) -> Result<(), At<TiffError>> {
        if let Some(ref limits) = self.limits {
            let width = pixels.width();
            let height = pixels.height();
            let pixel_count = width as u64 * height as u64;
            if let Some(max_px) = limits.max_pixels
                && pixel_count > max_px
            {
                return Err(at!(TiffError::from(zencodec::LimitExceeded::Pixels {
                    actual: pixel_count,
                    max: max_px,
                })));
            }
            if let Some(max_w) = limits.max_width
                && width > max_w
            {
                return Err(at!(TiffError::from(zencodec::LimitExceeded::Width {
                    actual: width,
                    max: max_w,
                })));
            }
            if let Some(max_h) = limits.max_height
                && height > max_h
            {
                return Err(at!(TiffError::from(zencodec::LimitExceeded::Height {
                    actual: height,
                    max: max_h,
                })));
            }
            if let Some(max_mem) = limits.max_memory_bytes {
                let bpp = pixels.format().layout().bytes_per_pixel() as u64;
                let estimated = pixel_count.saturating_mul(bpp);
                if estimated > max_mem {
                    return Err(at!(TiffError::from(zencodec::LimitExceeded::Memory {
                        actual: estimated,
                        max: max_mem,
                    })));
                }
            }
        }
        Ok(())
    }
}

impl zencodec::encode::Encoder for TiffCodecEncoder {
    type Error = At<CodecError>;

    fn reject(op: zencodec::UnsupportedOperation) -> At<CodecError> {
        CodecError::of(at!(TiffError::from(op)))
    }

    fn encode(self, pixels: PixelView<'_>) -> Result<EncodeOutput, At<CodecError>> {
        let stop: &dyn Stop = &self.pulse;

        self.check_limits(&pixels).map_err(CodecError::of)?;

        let encode_meta = lower_metadata(self.metadata.as_ref(), &self.policy, &pixels)
            .map_err(CodecError::of)?;
        if self.require_metadata
            && let Some(required) = self.metadata.as_ref()
            && (required.icc_profile.is_some()
                && required.icc_profile.as_deref() != encode_meta.icc.as_deref()
                || required.xmp.is_some() && required.xmp.as_deref() != encode_meta.xmp.as_deref())
        {
            return Err(CodecError::of(at!(TiffError::from(
                zencodec::UnsupportedOperation::MetadataRetention
            ))));
        }

        let image =
            ImageCharacteristics::new(pixels.width(), pixels.height(), pixels.format().clone());
        let config = self
            .config
            .resolved_config(&image, |_| {})
            .map_err(|err| CodecError::of(at!(err)))?;
        let encoded = crate::encode::encode_with_meta(&pixels, &config, &encode_meta, stop)
            .map_err(CodecError::of)?;
        if let Some(limits) = self.limits {
            limits
                .check_output_size(encoded.len() as u64)
                .map_err(|e| CodecError::of(at!(TiffError::from(e))))?;
        }
        Ok(EncodeOutput::new(encoded, ImageFormat::Tiff))
    }
}

/// These describe the same pending display transform, so never compose them.
fn pending_orientation(a: Orientation, b: Orientation) -> crate::Result<Orientation> {
    if a.is_identity() {
        Ok(b)
    } else if b.is_identity() || a == b {
        Ok(a)
    } else {
        Err(at!(TiffError::InvalidInput(
            "conflicting TIFF orientations".into()
        )))
    }
}

/// Lower the requested [`Metadata`] (already filtered by any
/// [`try_with_metadata_policy`](zencodec::encode::EncodeJob::try_with_metadata_policy))
/// plus the color-emit policy into the format-agnostic
/// [`crate::encode::TiffEncodeMeta`] the encoder writes.
///
/// TIFF carries color through ICC. The plan is based on the active samples
/// and can keep an existing profile or synthesize an RGB or gray profile.
pub(crate) fn lower_metadata(
    meta: Option<&Metadata>,
    policy: &EncodePolicy,
    pixels: &PixelView<'_>,
) -> crate::Result<crate::encode::TiffEncodeMeta> {
    let empty = Metadata::none();
    let meta = meta.unwrap_or(&empty);
    let spec = pixels.format();
    let orientation = pending_orientation(pixels.orientation(), meta.orientation)?;
    let mut src = SourceColor::default().with_channel_count(spec.layout().channels() as u8);
    if let Some(c) = meta.cicp {
        src = src.with_cicp(c).with_color_authority(ColorAuthority::Cicp);
    }

    let color_policy = policy.resolve_color(ColorEmitPolicy::Balanced);
    let allow_profile = color_policy.fields().icc != zencodec::IccRetention::Drop;
    // A gray spec carries a transfer but no RGB primaries. A compatible
    // explicit CICP can select its native white for profile synthesis.
    let gray_cicp = meta.cicp.filter(|c| {
        allow_profile
            && color_policy != ColorEmitPolicy::Verbatim
            && !matches!(c.color_primaries, 1 | 2)
            && c.matrix_coefficients == 0
            && c.full_range
            && matches!(
                spec.color(),
                zenpixels::ColorSpace::Gray { transfer, range: zenpixels::SignalRange::Full, .. }
                    if transfer.to_cicp() == Some(c.transfer_characteristics)
            )
    });

    let source_icc = crate::encode::active_icc(spec).or(meta.icc_profile.as_ref());
    let (source_icc, opaque_icc) = match source_icc {
        Some(profile) if crate::decode::icc_color_space(profile).is_none() => (None, Some(profile)),
        profile => (profile, None),
    };
    // Opaque ICC bytes are compatible with the legacy metadata path when
    // the active samples do not require a different color profile.
    let fallback = || {
        opaque_icc
            .filter(|_| allow_profile)
            .map(|profile| profile.to_vec())
    };
    // TIFF can declare unprofiled inks through PhotometricInterpretation.
    // There is no RGB transfer or CICP tuple to synthesize for those samples.
    let icc = if source_icc.is_none()
        && meta.cicp.is_none()
        && matches!(
            spec.color(),
            zenpixels::ColorSpace::Cmyk {
                icc: None,
                inverted: false,
                ..
            } | zenpixels::ColorSpace::Rgb {
                transfer: zenpixels::Transfer::Unknown,
                ..
            } | zenpixels::ColorSpace::Gray {
                transfer: zenpixels::Transfer::Unknown,
                ..
            }
        ) {
        fallback()
    } else {
        if let Some(profile) = source_icc {
            src = src
                .with_icc_profile(profile.clone())
                .with_color_authority(ColorAuthority::Icc);
        }
        let plan = resolve_color_emit(&src, spec.color(), &TIFF_ENCODE_CAPS, color_policy)
            .map_err(|error| at!(TiffError::Encode(alloc::format!("{error}"))))?;
        match plan.icc {
            IccDisposition::KeepSource => source_icc.map(|profile| profile.to_vec()),
            IccDisposition::SynthesizeFrom(cicp) => synth_icc_from_cicp(cicp, false)?,
            IccDisposition::SynthesizeGrayFrom(cicp) => {
                synth_icc_from_cicp(gray_cicp.unwrap_or(cicp), true)?
            }
            IccDisposition::Drop => gray_cicp
                .map(|cicp| synth_icc_from_cicp(cicp, true))
                .transpose()?
                .flatten()
                .or_else(fallback),
            _ => None,
        }
    };
    let exif = meta.exif.as_deref().map(<[u8]>::to_vec);
    let xmp = meta.xmp.as_deref().map(<[u8]>::to_vec);

    Ok(crate::encode::TiffEncodeMeta {
        icc,
        xmp,
        exif,
        orientation,
    })
}

/// Materialize an ICC profile for a full CICP (primaries **and** transfer) via
/// the transfer-aware [`synthesize_icc_for_cicp`]. Returns `None` for the
/// sRGB/BT.709 default. A requested CICP whose ICC representation cannot
/// be synthesized causes an encode error.
///
/// [`synthesize_icc_for_cicp`]: zenpixels_convert::icc_profiles::SynthesizedIcc::for_cicp
fn synth_icc_from_cicp(cicp: Cicp, gray: bool) -> crate::Result<Option<Vec<u8>>> {
    use zenpixels_convert::icc_profiles::SynthesizedIcc;
    let synthesis = if gray {
        SynthesizedIcc::for_gray_cicp(cicp)
    } else {
        SynthesizedIcc::for_cicp(cicp)
    };
    match synthesis {
        SynthesizedIcc::Profile(bytes) => Ok(Some(bytes.into_owned())),
        SynthesizedIcc::NotNeeded => Ok(None),
        // TIFF carries colour only as ICC: writing the pixels without one
        // would relabel them sRGB.
        _ => Err(at!(TiffError::Encode(alloc::format!(
            "no ICC profile for CICP {}/{}/{}; TIFF can carry colour only as ICC",
            cicp.color_primaries,
            cicp.transfer_characteristics,
            cicp.matrix_coefficients
        )))),
    }
}

// ══════════════════════════════════════════════════════════════════════
// Decode: TiffDecoderCodecConfig → TiffDecodeJob → TiffCodecDecoder
// ══════════════════════════════════════════════════════════════════════

// ── TiffDecoderCodecConfig ────────────────────────────────────────────

/// Decoding configuration for TIFF via zencodec traits.
///
/// Wraps [`TiffDecodeConfig`] and implements [`zencodec::decode::DecoderConfig`].
#[derive(Clone, Debug)]
pub struct TiffDecoderCodecConfig {
    inner: TiffDecodeConfig,
}

impl Default for TiffDecoderCodecConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl TiffDecoderCodecConfig {
    /// Create a new TIFF decoder config with default resource limits.
    pub fn new() -> Self {
        Self {
            inner: TiffDecodeConfig::default(),
        }
    }

    /// Create from an existing [`TiffDecodeConfig`].
    pub fn from_config(config: TiffDecodeConfig) -> Self {
        Self { inner: config }
    }

    /// Access the inner [`TiffDecodeConfig`].
    pub fn inner(&self) -> &TiffDecodeConfig {
        &self.inner
    }

    /// Mutably access the inner [`TiffDecodeConfig`].
    pub fn inner_mut(&mut self) -> &mut TiffDecodeConfig {
        &mut self.inner
    }
}

impl zencodec::decode::DecoderConfig for TiffDecoderCodecConfig {
    type Error = At<CodecError>;
    type Job<'a> = TiffDecodeJob;

    fn formats() -> &'static [ImageFormat] {
        &[ImageFormat::Tiff]
    }

    fn supported_pixel_formats() -> &'static [PixelFormat] {
        TIFF_DECODE_DESCRIPTORS
    }

    fn capabilities() -> &'static DecodeCapabilities {
        &TIFF_DECODE_CAPS
    }

    /// Uncalibrated structural decode estimate (no heaptrack model yet).
    ///
    /// TIFF decode via `image-tiff` reads the full image into a decode buffer,
    /// then this crate produces the final pixel-output buffer. Measured peak
    /// (heaptrack sweep, `benchmarks/tiff_decode_mem_2026-06-23.tsv`): the common
    /// 8-bit interleaved path *moves* the decode buffer into the output (~1×
    /// output, used for `typ`); CMYK/palette/16-bit/sub-byte conversions hold the
    /// source and the converted dest concurrently (~2× output, used for
    /// `peak_max`), plus a ~350 KiB fixed scratch. The decode descriptor alone
    /// cannot tell which path a given file takes, so `typ` assumes the common
    /// direct path and `peak_max` the conversion bound. Decode is single-threaded;
    /// the throughput constant remains a rough structural guess.
    fn estimate_decode_resources(
        &self,
        image: &zencodec::estimate::ImageCharacteristics,
        compute: &zencodec::estimate::ComputeEnvironment,
    ) -> zencodec::estimate::ResourceEstimate {
        use zencodec::estimate::{ResourceEstimate, ThreadingInformation};
        let bpp = image.pixel_format().layout().bytes_per_pixel() as u64;
        // Final output buffer: W * H * bytes-per-output-pixel.
        let output = image.pixels().saturating_mul(bpp);
        // Measured (heaptrack, benchmarks/tiff_decode_mem_2026-06-23): ~350 KiB
        // fixed; the common 8-bit path moves the decode buffer into the output
        // (~1× output → typ), conversions hold source + dest (~2× output → peak_max).
        let scratch = 1u64 << 19; // ~350 KiB measured intercept, rounded to 512 KiB
        let typ = output.saturating_add(scratch);
        let peak_max = output.saturating_mul(2).saturating_add(scratch);
        // ~120 Mpix/s rough (uncalibrated, structural).
        let time_ms = (image.pixels() as f64 / 120_000.0) as u64;
        ResourceEstimate::new(typ, time_ms)
            .with_peak_memory_bytes_max(peak_max)
            .with_threading(ThreadingInformation::SERIAL)
            .at_cores(compute.cores())
    }

    fn job<'a>(self) -> Self::Job<'a> {
        TiffDecodeJob {
            config: self,
            pulse: zencodec::SharedPulse::default(),
            limits: None,
            max_input_bytes: None,
            policy: None,
            orientation: OrientationHint::Preserve,
        }
    }
}

// ── TiffDecodeJob ─────────────────────────────────────────────────────

/// Per-operation TIFF decode job.
pub struct TiffDecodeJob {
    config: TiffDecoderCodecConfig,
    pulse: zencodec::SharedPulse,
    limits: Option<ResourceLimits>,
    max_input_bytes: Option<u64>,
    policy: Option<DecodePolicy>,
    /// How to resolve the stored EXIF [`Orientation`] tag (tag 274) during
    /// decode. Default [`OrientationHint::Preserve`] — pixels stay in stored
    /// orientation and the intrinsic tag is reported. See
    /// [`DecodeJob::with_orientation`](zencodec::decode::DecodeJob::with_orientation).
    orientation: OrientationHint,
}

impl TiffDecodeJob {
    /// Build a `TiffDecodeConfig` that merges zencodec `ResourceLimits` with
    /// the base config's limits, preferring the per-job limits.
    fn effective_decode_config(&self) -> TiffDecodeConfig {
        let base = &self.config.inner;
        if let Some(ref limits) = self.limits {
            TiffDecodeConfig {
                max_pixels: limits.max_pixels.or(base.max_pixels),
                max_memory_bytes: limits.max_memory_bytes.or(base.max_memory_bytes),
                max_width: limits.max_width.or(base.max_width),
                max_height: limits.max_height.or(base.max_height),
                // Lower the zencodec 3-mode allocation preference onto the
                // crate-internal decode config so the untrusted-sized decode
                // buffers honor it.
                alloc_pref: alloc_pref_from_zencodec(limits.prefer_fallible_allocations),
                extra_output: self.orientation.bakes(),
                ..base.clone()
            }
        } else {
            TiffDecodeConfig {
                extra_output: self.orientation.bakes(),
                ..base.clone()
            }
        }
    }

    /// Apply decode policy to suppress metadata fields from probe results.
    fn apply_policy_to_info(&self, info: &mut ImageInfo) {
        if let Some(ref policy) = self.policy {
            if !policy.resolve_icc(true) {
                info.source_color.icc_profile = None;
            }
            if !policy.resolve_exif(true) {
                info.embedded_metadata.exif = None;
            }
            if !policy.resolve_xmp(true) {
                info.embedded_metadata.xmp = None;
            }
        }
    }
}

impl<'a> zencodec::decode::DecodeJob<'a> for TiffDecodeJob {
    type Error = At<CodecError>;
    type Dec = TiffCodecDecoder<'a>;
    type StreamDec = zencodec::decode::Unsupported<At<CodecError>>;
    type AnimationFrameDec = zencodec::decode::Unsupported<At<CodecError>>;

    fn with_pulse(mut self, pulse: zencodec::SharedPulse) -> Self {
        self.pulse = pulse;
        self
    }

    fn with_limits(mut self, limits: ResourceLimits) -> Self {
        self.max_input_bytes = limits.max_input_bytes;
        self.limits = Some(limits);
        self
    }

    fn try_set_policy(
        &mut self,
        policy: DecodePolicy,
    ) -> Result<(), zencodec::UnsupportedOperation> {
        if policy == DecodePolicy::none() {
            self.policy = None;
            return Ok(());
        }
        let mut admitted = DecodePolicy::none();
        admitted.allow_icc = policy.allow_icc;
        admitted.allow_exif = policy.allow_exif;
        admitted.allow_xmp = policy.allow_xmp;
        if admitted != policy {
            return Err(zencodec::UnsupportedOperation::DecodePolicy);
        }
        self.policy = Some(policy);
        Ok(())
    }

    fn with_orientation(mut self, hint: OrientationHint) -> Self {
        self.orientation = hint;
        self
    }

    /// Map every byte of `data` without decoding pixels; see
    /// `crate::inventory` for the walk and the dispositions.
    #[cfg(feature = "inventory")]
    fn inventory(&self, data: &[u8]) -> Result<zencodec::inventory::Inventory, At<CodecError>> {
        let stop: &dyn Stop = &self.pulse;
        stop.check()
            .map_err(|e| CodecError::of(at!(TiffError::from(e))))?;
        // The same input-size limit `decoder()` enforces.
        if let Some(max) = self.max_input_bytes
            && data.len() as u64 > max
        {
            return Err(CodecError::of(at!(TiffError::from(
                zencodec::LimitExceeded::InputSize {
                    actual: data.len() as u64,
                    max,
                }
            ))));
        }
        let policy = self.policy.as_ref();
        let limits = crate::decode::derive_tiff_limits(&self.effective_decode_config());
        let surf = crate::inventory::Surfaced {
            icc: policy.is_none_or(|p| p.resolve_icc(true)),
            exif: policy.is_none_or(|p| p.resolve_exif(true)),
            xmp: policy.is_none_or(|p| p.resolve_xmp(true)),
            // The value limits the decode applies (`decode::decode_inner`).
            decoding_buffer_size: limits.decoding_buffer_size as u64,
            ifd_value_size: limits.ifd_value_size as u64,
        };
        match crate::inventory::inventory(data, surf, stop) {
            Ok(inv) => Ok(inv),
            Err(crate::inventory::Failed::Stopped(r)) => {
                Err(CodecError::of(at!(TiffError::from(r))))
            }
            Err(crate::inventory::Failed::Parts(e)) => Err(at!(CodecError::from_parts(
                Some("zentiff"),
                zencodec::errors::CategorizedError::category(&e),
                alloc::boxed::Box::new(e),
            ))),
        }
    }

    fn probe(&self, data: &[u8]) -> Result<ImageInfo, At<CodecError>> {
        let tiff_info = crate::probe(data).map_err(CodecError::of)?;
        let mut info = tiff_info_to_image_info(&tiff_info);
        // Report consistently with what `decode()` produces under this hint.
        // `Preserve` (default) keeps the stored dims + intrinsic EXIF tag that
        // `tiff_info_to_image_info` already set; the bake hints report the
        // display (post-orientation) dims + `Identity`.
        info = report_probe_for_hint(info, self.orientation);
        self.apply_policy_to_info(&mut info);
        Ok(info)
    }

    fn output_info(&self, data: &[u8]) -> Result<OutputInfo, At<CodecError>> {
        let tiff_info = crate::probe(data).map_err(CodecError::of)?;
        let native_format =
            crate::decode::descriptor_for_info(&tiff_info, self.config.inner.native_samples)
                .map_err(CodecError::of)?;
        let has_alpha = native_format.layout().order().has_alpha_slot();
        // Report the post-orientation output geometry + the transform the
        // decoder will apply. `Preserve` applies nothing (output = stored dims,
        // `Identity` recorded); a bake hint outputs the resolved orientation's
        // dims and records it.
        let intrinsic = tiff_info.pending_orientation();
        let resolved = if self.orientation.bakes() {
            resolve_orientation(self.orientation, intrinsic)
        } else {
            Orientation::Identity
        };
        let (ow, oh) = resolved.output_dimensions(tiff_info.width, tiff_info.height);
        Ok(OutputInfo::full_decode(ow, oh, native_format)
            .with_alpha(has_alpha)
            .with_orientation_applied(resolved))
    }

    fn decoder(
        self,
        data: Cow<'a, [u8]>,
        _preferred: &[PixelFormat],
    ) -> Result<TiffCodecDecoder<'a>, At<CodecError>> {
        if let Some(max) = self.max_input_bytes
            && data.len() as u64 > max
        {
            return Err(CodecError::of(at!(TiffError::from(
                zencodec::LimitExceeded::InputSize {
                    actual: data.len() as u64,
                    max,
                }
            ))));
        }
        let decode_config = self.effective_decode_config();
        Ok(TiffCodecDecoder {
            config: self.config,
            decode_config,
            data,
            pulse: self.pulse,
            policy: self.policy,
            orientation: self.orientation,
        })
    }

    fn wrap_sink_error(e: zencodec::decode::SinkError) -> Self::Error {
        CodecError::of(at!(TiffError::InvalidInput(e.to_string())))
    }

    fn streaming_decoder(
        self,
        _data: Cow<'a, [u8]>,
        _preferred: &[PixelFormat],
    ) -> Result<zencodec::decode::Unsupported<At<CodecError>>, At<CodecError>> {
        Err(CodecError::of(at!(TiffError::from(
            zencodec::UnsupportedOperation::RowLevelDecode,
        ))))
    }

    fn animation_frame_decoder(
        self,
        _data: Cow<'a, [u8]>,
        _preferred: &[PixelFormat],
    ) -> Result<zencodec::decode::Unsupported<At<CodecError>>, At<CodecError>> {
        Err(CodecError::of(at!(TiffError::from(
            zencodec::UnsupportedOperation::AnimationDecode,
        ))))
    }

    /// Incremental (sans-I/O) decode: the header is reported as soon as it
    /// probes, and the image decodes through `push_decoder` once the whole
    /// file is offered. TIFF strips and tiles live at offsets the IFD names,
    /// so a seekable binding that fetches only the chunks a decode needs is a
    /// follow-up.
    fn dyn_incremental_decoder(
        self,
        preferred: &[PixelFormat],
    ) -> Result<
        alloc::boxed::Box<zencodec::decode::DynIncrementalDecoder>,
        zencodec::decode::BoxedError,
    > {
        Ok(zencodec::decode::erase_incremental(
            zencodec::helpers::WholeFileIncremental::new(self, preferred),
        ))
    }
}

// ── TiffCodecDecoder ──────────────────────────────────────────────────

/// Single-image TIFF decoder implementing [`zencodec::decode::Decode`].
pub struct TiffCodecDecoder<'a> {
    config: TiffDecoderCodecConfig,
    decode_config: TiffDecodeConfig,
    data: Cow<'a, [u8]>,
    pulse: zencodec::SharedPulse,
    policy: Option<DecodePolicy>,
    /// Resolved from [`TiffDecodeJob::orientation`]; drives the bake path in
    /// [`Decode::decode`](zencodec::decode::Decode::decode).
    orientation: OrientationHint,
}

impl TiffCodecDecoder<'_> {
    /// Apply decode policy to suppress metadata fields from probe results.
    fn apply_policy_to_info(&self, info: &mut ImageInfo) {
        if let Some(ref policy) = self.policy {
            if !policy.resolve_icc(true) {
                info.source_color.icc_profile = None;
            }
            if !policy.resolve_exif(true) {
                info.embedded_metadata.exif = None;
            }
            if !policy.resolve_xmp(true) {
                info.embedded_metadata.xmp = None;
            }
        }
    }
}

impl TiffCodecDecoder<'_> {
    /// Native-error body for [`Decode::decode`](zencodec::decode::Decode::decode)
    /// — returns the crate's own `crate::Result` (`At<TiffError>`) so the trait
    /// method stays a thin `.map_err(CodecError::of)` wrapper (Pattern B
    /// envelope boundary).
    fn decode_inner(self) -> crate::Result<DecodeOutput> {
        let stop: &dyn Stop = &self.pulse;
        let _ = self.config; // available for future config-level overrides

        let output = crate::decode(&self.data, &self.decode_config, stop)?;

        let mut info = tiff_info_to_image_info(&output.info);
        self.apply_policy_to_info(&mut info);

        let decoded =
            DecodeOutput::new(output.pixels, info).with_source_encoding_details(TiffSourceEncoding);
        // `Preserve` (default) returns the decoded output unchanged: stored
        // pixels + stored dims + intrinsic EXIF tag. A bake hint physically
        // rotates the buffer and rewrites the reported dims/tag to match.
        let output = apply_orientation_to_output(decoded, self.orientation)?;
        if self.orientation.bakes() {
            stop.check().map_err(|e| at!(TiffError::from(e)))?;
        }
        Ok(output)
    }
}

impl zencodec::decode::Decode for TiffCodecDecoder<'_> {
    type Error = At<CodecError>;

    fn decode(self) -> Result<DecodeOutput, At<CodecError>> {
        self.decode_inner().map_err(CodecError::of)
    }
}

// ══════════════════════════════════════════════════════════════════════
// Helpers
// ══════════════════════════════════════════════════════════════════════

/// Convert a [`TiffInfo`] into a [`zencodec::ImageInfo`].
pub(crate) fn tiff_info_to_image_info(tiff: &TiffInfo) -> ImageInfo {
    let has_alpha = matches!(tiff.extra_samples(), [1 | 2])
        || matches!(
            tiff.color_type,
            crate::TiffColorType::RGBA(_) | crate::TiffColorType::CMYKA(_)
        );

    let orientation = tiff.pending_orientation();

    // `with_bit_depth` / `with_channel_count` populate `source_color.bit_depth`
    // and `source_color.channel_count` (they are convenience setters for those
    // SourceColor fields — `ImageInfo` has no separate top-level copies), so the
    // color-emit resolver and any consumer see the source's depth/channels.
    let mut info = ImageInfo::new(tiff.width, tiff.height, ImageFormat::Tiff)
        .with_alpha(has_alpha)
        .with_orientation(orientation)
        .with_bit_depth(tiff.bit_depth)
        .with_source_encoding_details(TiffSourceEncoding)
        .with_warnings(tiff.metadata_warnings().to_vec());

    if let Ok(count) = u8::try_from(tiff.channels) {
        info = info.with_channel_count(count);
    }

    // Multi-page TIFF
    if tiff.primary_pages > 1 {
        info = info.with_sequence(ImageSequence::Multi {
            image_count: Some(tiff.primary_pages),
            random_access: true,
        });
    }

    info.supplements.pyramid = tiff.pyramid;

    // Resolution
    if let Some((x_dpi, y_dpi)) = tiff.dpi {
        let unit = match tiff.resolution_unit {
            Some(3) => ResolutionUnit::Centimeter,
            _ => ResolutionUnit::Inch,
        };
        // Store original resolution values (not converted DPI)
        let (x_res, y_res) = if unit == ResolutionUnit::Centimeter {
            // Convert DPI back to dots per centimeter for the Resolution struct
            (x_dpi / 2.54, y_dpi / 2.54)
        } else {
            (x_dpi, y_dpi)
        };
        info = info.with_resolution(Resolution {
            x: x_res,
            y: y_res,
            unit,
        });
    }

    // ICC profile
    if let Some(ref icc) = tiff.icc_profile {
        info = info.with_icc_profile(icc.clone());
    }

    // EXIF
    if let Some(ref exif) = tiff.exif {
        info = info.with_exif(exif.clone());
    }

    // XMP
    if let Some(ref xmp) = tiff.xmp {
        info = info.with_xmp(xmp.clone());
    }

    info
}

// ══════════════════════════════════════════════════════════════════════
// Orientation (EXIF tag 274) — adapter-only baking
// ══════════════════════════════════════════════════════════════════════
//
// TIFF carries orientation natively as the `Orientation` IFD tag (274); the
// raster the `tiff` crate decodes is always the *stored* orientation. The
// zencodec adapter honors `OrientationHint`:
//   - `Preserve` (default): leave the pixels stored; report the stored (coded)
//     dims + the intrinsic EXIF tag (`tiff_info_to_image_info` already does
//     this). The caller applies the orientation (e.g. via `display_width`).
//   - `Correct` / `CorrectAndTransform` / `ExactTransform`: physically bake the
//     resolved orientation into the buffer via `zenpixels_convert::orient`, then
//     report the display dims + `Orientation::Identity` (no orientation remains).
//
// image-tiff has no orientation bake of its own (see the Orientation tag note in
// decode.rs); the rotation is the adapter's responsibility, mirroring zenwebp's
// and zenavif's EXIF-orientation handling.

/// Resolve the net [`Orientation`] to bake into the *stored* pixels for `hint`,
/// given the image's intrinsic EXIF `intrinsic` orientation.
///
/// - [`Preserve`](OrientationHint::Preserve): nothing to bake — returns
///   [`Identity`](Orientation::Identity) (callers gate on [`OrientationHint::bakes`] first,
///   so this arm is a defensive default).
/// - [`Correct`](OrientationHint::Correct): the intrinsic orientation (applying
///   it to the stored pixels yields the upright image).
/// - [`ExactTransform`](OrientationHint::ExactTransform): the literal transform,
///   ignoring EXIF.
/// - [`CorrectAndTransform`](OrientationHint::CorrectAndTransform): the intrinsic
///   correction first, then the requested transform.
fn resolve_orientation(hint: OrientationHint, intrinsic: Orientation) -> Orientation {
    match hint {
        OrientationHint::Preserve => Orientation::Identity,
        OrientationHint::Correct => intrinsic,
        OrientationHint::ExactTransform(t) => t,
        OrientationHint::CorrectAndTransform(t) => intrinsic.then(t),
        // `OrientationHint` is `#[non_exhaustive]`; treat any future variant as a
        // no-op bake rather than guessing — the reported tag stays consistent.
        _ => Orientation::Identity,
    }
}

/// Bake `hint` into a decoded [`DecodeOutput`].
///
/// On the [`Preserve`](OrientationHint::Preserve) path ([`OrientationHint::bakes`] is
/// `false`) the output is returned unchanged: pixels stay in stored orientation
/// and `ImageInfo` keeps the stored dims + intrinsic EXIF tag that
/// [`tiff_info_to_image_info`] already set.
///
/// Otherwise the resolved orientation (see [`resolve_orientation`]) is physically
/// applied to the pixels via [`zenpixels_convert::orient::apply_orientation`],
/// and the reported `ImageInfo` is rewritten to the baked buffer's dimensions
/// with [`Orientation::Identity`] (the pixels are final — no orientation remains
/// to apply). The intrinsic EXIF orientation is read from the `ImageInfo` the
/// decode path already computed, so it matches what `probe()` reports.
fn apply_orientation_to_output(
    output: DecodeOutput,
    hint: OrientationHint,
) -> crate::Result<DecodeOutput> {
    if !hint.bakes() {
        return Ok(output);
    }
    let (buf, mut details) = output.into_parts();
    let resolved = resolve_orientation(hint, details.info.orientation);
    let baked = if resolved.is_identity() {
        buf.with_orientation(Orientation::Identity)
    } else {
        let mut oriented = zenpixels_convert::orient::apply_orientation(&buf.as_view(), resolved)
            .map_err(|err| {
                err.map_error(|error| match error {
                    zenpixels_convert::ConvertError::AllocationFailed => {
                        TiffError::LimitExceeded("TIFF orientation allocation failed".into())
                    }
                    error => {
                        TiffError::Decode(alloc::format!("could not orient decoded TIFF: {error}"))
                    }
                })
            })?
            .with_origin(buf.origin().clone());
        oriented.assume_claims(buf.attached_claims());
        oriented
    };

    details.info.width = baked.width();
    details.info.height = baked.height();
    details.info = details.info.with_orientation(Orientation::Identity);
    Ok(DecodeOutput::from_parts(baked, details))
}

/// Rewrite a probe [`ImageInfo`] (stored dims + intrinsic EXIF tag, as produced
/// by [`tiff_info_to_image_info`]) to match what [`apply_orientation_to_output`]
/// reports for `hint`.
///
/// On the [`Preserve`](OrientationHint::Preserve) path the info is returned
/// unchanged. On a bake hint the dims are set to the resolved orientation's
/// output geometry and the tag becomes [`Orientation::Identity`].
fn report_probe_for_hint(mut info: ImageInfo, hint: OrientationHint) -> ImageInfo {
    if !hint.bakes() {
        return info;
    }
    let resolved = resolve_orientation(hint, info.orientation);
    let (ow, oh) = resolved.output_dimensions(info.width, info.height);
    info.width = ow;
    info.height = oh;
    info.with_orientation(Orientation::Identity)
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;
    use zencodec::decode::{Decode, DecodeJob, DecoderConfig};
    use zencodec::encode::{EncodeJob, Encoder, EncoderConfig};
    use zenpixels::PixelBuf;

    /// Helper: encode via the zencodec trait flow.
    fn encode_pixels(slice: PixelView<'_>) -> EncodeOutput {
        let config = TiffEncoderCodecConfig::new();
        config.job().encoder().unwrap().encode(slice).unwrap()
    }

    #[test]
    fn fidelity_is_always_lossless() {
        use zencodec::encode::Fidelity;
        // Best-effort fidelity selection keeps TIFF lossless for all targets.
        assert_eq!(
            TiffEncoderCodecConfig::new().resolved_target_fidelity(),
            Some(Fidelity::Lossless)
        );
        assert_eq!(
            TiffEncoderCodecConfig::new()
                .with_fidelity(Fidelity::codec_quality(50.0))
                .resolved_target_fidelity(),
            Some(Fidelity::Lossless)
        );
        assert_eq!(
            TiffEncoderCodecConfig::new()
                .with_fidelity(Fidelity::butteraugli(1.0))
                .resolved_target_fidelity(),
            Some(Fidelity::Lossless)
        );
    }

    /// Helper: decode via the zencodec trait flow.
    fn decode_bytes(data: &[u8]) -> DecodeOutput {
        let config = TiffDecoderCodecConfig::new();
        let job = config.job();
        let decoder = job.decoder(Cow::Borrowed(data), &[]).unwrap();
        decoder.decode().unwrap()
    }

    #[test]
    fn roundtrip_rgb8() {
        let w = 4u32;
        let h = 2u32;
        let pixels: Vec<u8> = (0..w * h * 3).map(|i| (i % 256) as u8).collect();
        let buf = PixelBuf::from_typed(pixels.clone(), w, h, PixelFormat::RGB8_SRGB).unwrap();
        let slice = buf.as_view();

        let encoded = encode_pixels(slice);
        assert_eq!(encoded.format(), ImageFormat::Tiff);
        assert!(!encoded.is_empty());

        let decoded = decode_bytes(encoded.data());
        assert_eq!(decoded.width(), w);
        assert_eq!(decoded.height(), h);
        assert_eq!(decoded.info().format, ImageFormat::Tiff);

        // Verify pixel data roundtrips
        let out_pixels = decoded.pixels();
        assert_eq!(
            out_pixels.to_contiguous_bytes().unwrap().as_ref(),
            &pixels[..]
        );
    }

    #[test]
    fn roundtrip_gray8() {
        let w = 3u32;
        let h = 3u32;
        let pixels: Vec<u8> = (0..w * h).map(|i| (i * 28 % 256) as u8).collect();
        let buf = PixelBuf::from_typed(pixels.clone(), w, h, PixelFormat::GRAY8_SRGB).unwrap();
        let slice = buf.as_view();

        let encoded = encode_pixels(slice);
        let decoded = decode_bytes(encoded.data());
        assert_eq!(decoded.width(), w);
        assert_eq!(decoded.height(), h);
        assert_eq!(
            decoded.pixels().to_contiguous_bytes().unwrap().as_ref(),
            &pixels[..]
        );
    }

    #[test]
    fn probe_via_trait() {
        // Encode, then probe the result
        let w = 2u32;
        let h = 2u32;
        let pixels = vec![255u8; (w * h * 4) as usize];
        let buf = PixelBuf::from_typed(pixels.clone(), w, h, PixelFormat::RGBA8_SRGB).unwrap();
        let encoded = encode_pixels(buf.as_view());

        let config = TiffDecoderCodecConfig::new();
        let job = config.job();
        let info = job.probe(encoded.data()).unwrap();
        assert_eq!(info.width, w);
        assert_eq!(info.height, h);
        assert_eq!(info.format, ImageFormat::Tiff);
        assert!(info.has_alpha);
    }

    #[test]
    fn output_info_via_trait() {
        let w = 2u32;
        let h = 2u32;
        let pixels = vec![128u8; (w * h * 3) as usize];
        let buf = PixelBuf::from_typed(pixels, w, h, PixelFormat::RGB8_SRGB).unwrap();
        let encoded = encode_pixels(buf.as_view());

        let config = TiffDecoderCodecConfig::new();
        let job = config.job();
        let output_info = job.output_info(encoded.data()).unwrap();
        assert_eq!(output_info.width, w);
        assert_eq!(output_info.height, h);
        assert!(!output_info.has_alpha);
    }

    #[test]
    fn animation_encode_rejected() {
        let config = TiffEncoderCodecConfig::new();
        let result = config.job().animation_frame_encoder();
        assert!(result.is_err());
    }

    #[test]
    fn streaming_decode_rejected() {
        let config = TiffDecoderCodecConfig::new();
        let job = config.job();
        let result = job.streaming_decoder(Cow::Borrowed(&[]), &[]);
        assert!(result.is_err());
    }

    #[test]
    fn animation_decode_rejected() {
        let config = TiffDecoderCodecConfig::new();
        let job = config.job();
        let result = job.animation_frame_decoder(Cow::Borrowed(&[]), &[]);
        assert!(result.is_err());
    }

    #[test]
    fn encoder_config_traits() {
        assert_eq!(TiffEncoderCodecConfig::format(), ImageFormat::Tiff);
        assert!(TiffEncoderCodecConfig::capabilities().lossless());
        assert!(!TiffEncoderCodecConfig::supported_pixel_formats().is_empty());
    }

    #[test]
    fn decoder_config_traits() {
        assert_eq!(TiffDecoderCodecConfig::formats(), &[ImageFormat::Tiff]);
        assert!(TiffDecoderCodecConfig::capabilities().cheap_probe());
        assert!(!TiffDecoderCodecConfig::supported_pixel_formats().is_empty());
    }

    #[test]
    fn lossless_always_true() {
        let config = TiffEncoderCodecConfig::new();
        assert_eq!(
            config.resolved_target_fidelity(),
            Some(zencodec::encode::Fidelity::Lossless)
        );
    }

    #[test]
    fn source_encoding_is_lossless() {
        let w = 2u32;
        let h = 2u32;
        let pixels = vec![0u8; (w * h * 3) as usize];
        let buf = PixelBuf::from_typed(pixels, w, h, PixelFormat::RGB8_SRGB).unwrap();
        let encoded = encode_pixels(buf.as_view());
        let decoded = decode_bytes(encoded.data());
        let details = decoded.source_encoding_details().unwrap();
        assert!(details.is_lossless());
        assert_eq!(details.source_generic_quality(), None);
    }

    #[test]
    fn decode_policy_suppresses_metadata() {
        // Encode a simple image
        let w = 2u32;
        let h = 2u32;
        let pixels = vec![0u8; (w * h * 3) as usize];
        let buf = PixelBuf::from_typed(pixels, w, h, PixelFormat::RGB8_SRGB).unwrap();
        let encoded = encode_pixels(buf.as_view());

        // Decode with metadata suppression policy
        let config = TiffDecoderCodecConfig::new();
        let policy = DecodePolicy::none()
            .with_allow_icc(false)
            .with_allow_exif(false)
            .with_allow_xmp(false);
        let job = config.job().try_with_policy(policy).unwrap();
        let info = job.probe(encoded.data()).unwrap();
        // ICC, EXIF, XMP should all be None
        assert!(info.source_color.icc_profile.is_none());
        assert!(info.embedded_metadata.exif.is_none());
        assert!(info.embedded_metadata.xmp.is_none());
    }

    #[test]
    fn estimate_encode_lzw_includes_stream_scratch() {
        use crate::Compression;
        use zencodec::estimate::{ComputeEnvironment, ImageCharacteristics};

        let image = ImageCharacteristics::new(1024, 768, PixelFormat::RGBA8_SRGB);
        let compute = ComputeEnvironment::conservative();

        let uncompressed = TiffEncoderCodecConfig::from_config(
            TiffEncodeConfig::new().with_compression(Compression::Uncompressed),
        )
        .estimate_encode_resources(&image, &compute);
        let lzw = TiffEncoderCodecConfig::from_config(
            TiffEncodeConfig::new().with_compression(Compression::Lzw),
        )
        .estimate_encode_resources(&image, &compute);
        let packbits = TiffEncoderCodecConfig::from_config(
            TiffEncodeConfig::new().with_compression(Compression::PackBits),
        )
        .estimate_encode_resources(&image, &compute);

        const LZW_STREAM_SCRATCH: u64 = 16 << 20;
        assert!(
            lzw.peak_memory_bytes_est().unwrap()
                >= uncompressed.peak_memory_bytes_est().unwrap() + LZW_STREAM_SCRATCH
        );
        assert!(
            lzw.peak_memory_bytes_max().unwrap()
                >= uncompressed.peak_memory_bytes_max().unwrap() + LZW_STREAM_SCRATCH
        );
        assert_eq!(
            packbits.peak_memory_bytes_est(),
            uncompressed.peak_memory_bytes_est()
        );
        assert_eq!(
            packbits.peak_memory_bytes_max(),
            uncompressed.peak_memory_bytes_max()
        );

        // Also verify effort-selected LZW vs Uncompressed resolves the same scratch.
        let effort_uncompressed = TiffEncoderCodecConfig::new()
            .try_with_effort(Effort::codec_specific(0))
            .unwrap()
            .estimate_encode_resources(&image, &compute);
        assert_eq!(
            effort_uncompressed.peak_memory_bytes_est(),
            uncompressed.peak_memory_bytes_est()
        );
        #[cfg(feature = "lzw")]
        {
            let effort_lzw = TiffEncoderCodecConfig::new()
                .try_with_effort(Effort::codec_specific(2))
                .unwrap()
                .estimate_encode_resources(&image, &compute);
            assert!(
                effort_lzw.peak_memory_bytes_est().unwrap()
                    >= effort_uncompressed.peak_memory_bytes_est().unwrap() + LZW_STREAM_SCRATCH
            );
            assert!(
                effort_lzw.peak_memory_bytes_max().unwrap()
                    >= effort_uncompressed.peak_memory_bytes_max().unwrap() + LZW_STREAM_SCRATCH
            );
        }
    }
}
