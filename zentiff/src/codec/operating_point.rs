//! TIFF's lossless compression ladder and checked parameter resolver.

use crate::tiff;
use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use zencodec::ImageFormat;
use zencodec::encode::{
    ConflictPolicy, ConflictResolution, CustomCodecParams, CustomParamsError, DecodeComplexity,
    DecodeComplexityError, DecodeComplexityOption, Effort, EffortError, EffortStep, EffortSupport,
    EncodeParams, EncodeParamsError, EncoderConfig, Fidelity, OperatingPoint, ResolutionAdjustment,
    ResolutionAxis, custom_params_eq,
};
use zencodec::estimate::{ContentClass, ImageCharacteristics};
use zenpixels::ChannelOrder;

use super::TiffEncoderCodecConfig;
use crate::{Compression, Predictor, TiffEncodeConfig};

/// Optional native TIFF settings for [`zencodec::encode::EncodeParams`].
///
/// An omitted field inherits its setting from the encoder configuration.
/// Compression overlaps standard effort and decode-complexity controls.
/// Predictor and BigTIFF layout are independent of those controls. The writer
/// applies prediction only to LZW or Deflate and disables it for gray+alpha.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TiffCustomParams {
    compression: Option<Compression>,
    predictor: Option<Predictor>,
    big_tiff: Option<bool>,
}

impl TiffCustomParams {
    /// Start with all native settings inherited.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            compression: None,
            predictor: None,
            big_tiff: None,
        }
    }

    /// Pin a compression method.
    #[must_use]
    pub const fn with_compression(mut self, compression: Compression) -> Self {
        self.compression = Some(compression);
        self
    }

    /// Set sample prediction. Horizontal prediction uses TIFF's floating-point
    /// predictor for floating-point samples.
    #[must_use]
    pub const fn with_predictor(mut self, predictor: Predictor) -> Self {
        self.predictor = Some(predictor);
        self
    }

    /// Select BigTIFF or classic TIFF offsets.
    #[must_use]
    pub const fn with_big_tiff(mut self, big_tiff: bool) -> Self {
        self.big_tiff = Some(big_tiff);
        self
    }

    /// Pinned compression method, if set.
    #[must_use]
    pub const fn compression(&self) -> Option<Compression> {
        self.compression
    }

    /// Requested sample prediction, if set.
    #[must_use]
    pub const fn predictor(&self) -> Option<Predictor> {
        self.predictor
    }

    /// Requested BigTIFF setting, if set.
    #[must_use]
    pub const fn big_tiff(&self) -> Option<bool> {
        self.big_tiff
    }

    fn overlay(&mut self, patch: Self) {
        self.compression = patch.compression.or(self.compression);
        self.predictor = patch.predictor.or(self.predictor);
        self.big_tiff = patch.big_tiff.or(self.big_tiff);
    }
}

impl CustomCodecParams for TiffCustomParams {
    fn format(&self) -> ImageFormat {
        ImageFormat::Tiff
    }

    fn dyn_eq(&self, other: &dyn CustomCodecParams) -> bool {
        custom_params_eq(self, other)
    }
}

pub(super) const DEFAULT_COMPRESSION: Compression = if cfg!(feature = "lzw") {
    Compression::Lzw
} else if cfg!(feature = "deflate") {
    Compression::Deflate
} else {
    Compression::Uncompressed
};

// Keep normalized values stable when features or a decode constraint remove a
// stop. The codec-specific integer is the existing TIFF sweep compute tier.
const EFFORT_RANGE: [i32; 2] = [0, 3];
const STOPS: [(Compression, &str); 4] = [
    (Compression::Uncompressed, "Uncompressed"),
    (Compression::PackBits, "PackBits"),
    (Compression::Lzw, "LZW"),
    (Compression::Deflate, "Deflate (balanced)"),
];

impl Compression {
    fn compiled(self) -> bool {
        match self {
            Self::Lzw => cfg!(feature = "lzw"),
            Self::Deflate => cfg!(feature = "deflate"),
            Self::Uncompressed | Self::PackBits => true,
        }
    }

    fn fast_decode(self) -> bool {
        matches!(self, Self::Uncompressed | Self::PackBits)
    }

    fn fixed_effort(self) -> Effort {
        Effort::fixed(Effort::normalize_from_range(
            i32::from(self.effort_tier()),
            EFFORT_RANGE,
        ))
    }

    // Structural estimates relative to a baseline 8-bit 4:2:0 JPEG. Predictors,
    // wider samples, strip layout and storage can change measured throughput.
    fn decode_cost(self) -> f32 {
        match self {
            Self::Uncompressed => 0.2,
            Self::PackBits => 0.4,
            Self::Lzw => 1.2,
            Self::Deflate => 1.5,
        }
    }

    fn decode_option(self) -> DecodeComplexityOption {
        let tier = self.effort_tier();
        let label = STOPS[usize::from(tier)].1;
        let option = if self.fast_decode() {
            DecodeComplexityOption::new(DecodeComplexity::Fastest, label)
        } else {
            DecodeComplexityOption::default_combined(label)
        };
        option.with_decode_cost(self.decode_cost())
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct TiffEncodingOptions {
    pub(super) effort: Option<Effort>,
    pub(super) decode_complexity: Option<DecodeComplexity>,
    snapped_decode_request: Option<DecodeComplexity>,
    custom: TiffCustomParams,
    policy: ConflictPolicy,
    requested_fidelity: Option<Fidelity>,
    adjustments: Vec<ResolutionAdjustment>,
}

impl TiffEncodingOptions {
    pub(super) fn requested_decode_complexity(&self) -> Option<DecodeComplexity> {
        self.snapped_decode_request.or(self.decode_complexity)
    }
}

impl TiffEncoderCodecConfig {
    pub(super) fn with_checked_effort(mut self, effort: Effort) -> Result<Self, EffortError> {
        validate_effort(effort, self.options.policy)?;
        self.options.effort = Some(effort);
        self.resolve_compression(None, |_| {})
            .map_err(|err| match err {
                EncodeParamsError::Effort(err) => err,
                _ => EffortError::Unsupported,
            })?;
        Ok(self)
    }

    pub(super) fn with_checked_decode_complexity(
        mut self,
        complexity: DecodeComplexity,
    ) -> Result<Self, DecodeComplexityError> {
        if !self
            .decode_options()
            .iter()
            .any(|option| option.matches(complexity))
        {
            return Err(DecodeComplexityError::Unsupported);
        }
        self.options.decode_complexity = Some(complexity);
        self.options.snapped_decode_request = None;
        self.resolve_compression(None, |_| {})
            .map_err(|_| DecodeComplexityError::Unsupported)?;
        Ok(self)
    }

    pub(super) fn effort_support(&self) -> EffortSupport {
        let pin = self.enforced_compression();
        let fastest = self.options.decode_complexity == Some(DecodeComplexity::Fastest);
        let steps: Vec<_> = STOPS
            .iter()
            .filter(|&&(method, _)| {
                method.compiled()
                    && pin.map_or_else(|| !fastest || method.fast_decode(), |pin| method == pin)
            })
            .map(|&(method, label)| {
                EffortStep::new(method.fixed_effort(), label)
                    .with_native_effort(i32::from(method.effort_tier()))
            })
            .collect();
        let mut support = EffortSupport::new(steps)
            .with_max_fixed(Some(1.0))
            .with_adaptive(pin.is_none());
        let first = support.steps().first().and_then(EffortStep::native_effort);
        let last = support.steps().last().and_then(EffortStep::native_effort);
        if let (Some(first), Some(last)) = (first, last)
            && (last - first + 1) as usize == support.steps().len()
        {
            support = support.with_native_range([first, last]);
        }
        support
    }

    fn enforced_compression(&self) -> Option<Compression> {
        if matches!(
            self.options.policy,
            ConflictPolicy::Strict | ConflictPolicy::PreferCustom
        ) {
            self.options
                .custom
                .compression
                .filter(|method| method.compiled())
        } else {
            None
        }
    }

    pub(super) fn decode_options(&self) -> Cow<'static, [DecodeComplexityOption]> {
        let options = &self.options;
        let unconstrained = self.enforced_compression().unwrap_or_else(|| {
            let effort = match options.effort {
                Some(Effort::Adaptive(_)) => Some(Effort::MAX_PRACTICAL),
                effort => effort,
            };
            effort
                .and_then(|effort| {
                    method_for_effort(effort, None, false, options.policy)
                        .ok()
                        .flatten()
                })
                .unwrap_or_else(|| options.custom.compression.unwrap_or(self.inner.compression))
        });
        let normal = unconstrained.decode_option();
        let choices = if unconstrained.fast_decode() {
            vec![
                normal
                    .with_alias(DecodeComplexity::Normal)
                    .with_alias(DecodeComplexity::Unconstrained),
            ]
        } else if self.enforced_compression().is_some()
            || (matches!(options.effort, Some(Effort::CodecSpecific(_)))
                && options.policy != ConflictPolicy::SnapToSupported)
        {
            vec![normal]
        } else {
            let fast = if options.effort.is_some() {
                Compression::PackBits
            } else {
                Compression::Uncompressed
            };
            vec![fast.decode_option(), normal]
        };
        Cow::Owned(choices)
    }

    pub(super) fn configure(mut self, params: &EncodeParams) -> Result<Self, EncodeParamsError> {
        let policy = params.conflict_policy();
        let (custom, foreign) = policy.extract_custom::<TiffCustomParams>(params)?;
        if let Some(fidelity) = params.fidelity() {
            self = self.try_with_fidelity(fidelity)?;
            self.options.requested_fidelity = Some(fidelity);
        }
        let options = &mut self.options;
        options.policy = policy;
        options.adjustments.clear();
        options.adjustments.extend(foreign);
        if let Some(custom) = custom {
            options.custom.overlay(*custom);
        }

        if params.effort().is_some() && params.generic_effort().is_some() {
            if policy == ConflictPolicy::Strict {
                return Err(CustomParamsError::Conflict {
                    axis: ResolutionAxis::Effort,
                    detail: "effort and generic_effort both set",
                }
                .into());
            }
            options
                .adjustments
                .push(ResolutionAdjustment::StandardOverridden {
                    axis: ResolutionAxis::Effort,
                    detail: "algebraic effort took precedence over generic_effort",
                });
        }
        if let Some(effort) = params
            .effort()
            .or_else(|| params.generic_effort().map(Effort::codec_specific))
        {
            validate_effort(effort, policy)?;
            options.effort = Some(effort);
        }
        if let Some(alpha) = params.alpha_quality() {
            if !(0.0..=100.0).contains(&alpha) {
                return Err(EncodeParamsError::InvalidValue {
                    axis: ResolutionAxis::AlphaQuality,
                    detail: "alpha quality must be finite and in 0..=100",
                });
            }
            let detail = "TIFF encodes alpha losslessly";
            if policy == ConflictPolicy::Strict {
                return Err(EncodeParamsError::UnsupportedKnob {
                    axis: ResolutionAxis::AlphaQuality,
                    detail,
                });
            }
            options
                .adjustments
                .push(ResolutionAdjustment::IgnoredUnsupported {
                    axis: ResolutionAxis::AlphaQuality,
                    detail,
                });
        }
        if params.prefer_streaming().is_some() {
            options
                .adjustments
                .push(ResolutionAdjustment::IgnoredUnsupported {
                    axis: ResolutionAxis::Streaming,
                    detail: "TIFF's zencodec encoder buffers the image",
                });
        }
        if let Some(tier) = params.decode_complexity() {
            let selected = if is_supported_tier(tier) {
                tier
            } else if policy == ConflictPolicy::SnapToSupported {
                tier.snap_to_supported(&self.decode_options())
                    .ok_or(DecodeComplexityError::Unsupported)?
                    .tier()
            } else {
                return Err(DecodeComplexityError::Unsupported.into());
            };
            self.options.decode_complexity = Some(selected);
            self.options.snapped_decode_request = (selected != tier).then_some(tier);
        }
        self.resolve_compression(None, |_| {})?;
        Ok(self)
    }

    fn resolve_compression(
        &self,
        image: Option<&ImageCharacteristics>,
        mut record: impl FnMut(ResolutionAdjustment),
    ) -> Result<Compression, EncodeParamsError> {
        let options = &self.options;
        let policy = options.policy;
        let mut fastest = options.decode_complexity == Some(DecodeComplexity::Fastest);
        let mut pin = options.custom.compression;
        if let Some(method) = pin
            && fastest
            && !method.fast_decode()
        {
            let (winner, adjustment) = policy.resolve_conflict(
                ResolutionAxis::DecodeComplexity,
                "compression",
                "Fastest requires uncompressed or PackBits strips",
            )?;
            record(adjustment);
            match winner {
                ConflictResolution::UseStandard => pin = None,
                ConflictResolution::UseCustom => fastest = false,
            }
        }

        let effort_method = options
            .effort
            .map(|effort| method_for_effort(effort, image, fastest, policy))
            .transpose()?
            .flatten();
        if let (Some(effort), Some(method)) = (options.effort, effort_method) {
            let axis = ResolutionAxis::Effort;
            if matches!(effort, Effort::Fixed(level) | Effort::Adaptive(level) if level > 1.0) {
                record(ResolutionAdjustment::Clamped {
                    axis,
                    detail: "TIFF has no archival effort stops",
                });
            }
            match effort {
                Effort::Fixed(level) if Effort::fixed(level.min(1.0)) != method.fixed_effort() => {
                    record(ResolutionAdjustment::Snapped {
                        axis,
                        detail: "nearest supported TIFF compression stop",
                    });
                }
                Effort::Adaptive(_) => {
                    record(ResolutionAdjustment::Snapped {
                        axis,
                        detail: "image geometry resolved to a TIFF compression stop",
                    });
                }
                Effort::CodecSpecific(tier) if tier != i32::from(method.effort_tier()) => {
                    record(ResolutionAdjustment::Snapped {
                        axis,
                        detail: "requested native TIFF compression stop is unavailable",
                    });
                }
                _ => {}
            }
        }
        if let (Some(pinned), Some(effort_method)) = (pin, effort_method)
            && pinned != effort_method
        {
            let (winner, adjustment) = policy.resolve_conflict(
                ResolutionAxis::Effort,
                "compression",
                "effort selects a different TIFF compression method",
            )?;
            record(adjustment);
            if winner == ConflictResolution::UseStandard {
                pin = None;
            }
        }

        let baseline = if image.is_none() && matches!(options.effort, Some(Effort::Adaptive(_))) {
            DEFAULT_COMPRESSION
        } else {
            self.inner.compression
        };
        let method = pin.or(effort_method).unwrap_or(baseline);
        if fastest && !method.fast_decode() {
            return Ok(Compression::Uncompressed);
        }
        if !method.compiled() {
            if policy == ConflictPolicy::SnapToSupported {
                record(ResolutionAdjustment::Snapped {
                    axis: ResolutionAxis::Custom,
                    detail: "TIFF compression requires its Cargo feature",
                });
                return Ok(nearest_compression(
                    i32::from(method.effort_tier()),
                    fastest,
                ));
            }
            return Err(EncodeParamsError::UnsupportedKnob {
                axis: ResolutionAxis::Custom,
                detail: "TIFF compression requires its Cargo feature",
            });
        }
        Ok(method)
    }

    pub(super) fn resolved_config(
        &self,
        image: &ImageCharacteristics,
        mut record: impl FnMut(ResolutionAdjustment),
    ) -> Result<TiffEncodeConfig, EncodeParamsError> {
        let custom = self.options.custom;
        let mut config = TiffEncodeConfig {
            compression: self.resolve_compression(Some(image), &mut record)?,
            predictor: custom.predictor.unwrap_or(self.inner.predictor),
            big_tiff: custom.big_tiff.unwrap_or(self.inner.big_tiff),
        };
        if config.effective_predictor(image.pixel_format()) == tiff::encoder::Predictor::None {
            if custom.predictor == Some(Predictor::Horizontal) {
                record(ResolutionAdjustment::IgnoredUnsupported {
                    axis: ResolutionAxis::Custom,
                    detail: "prediction is inactive for this compression or pixel layout",
                });
            }
            config.predictor = Predictor::None;
        }
        Ok(config)
    }

    pub(super) fn operating_point(
        &self,
        image: &ImageCharacteristics,
    ) -> Result<OperatingPoint, EncodeParamsError> {
        if image.frame_count() != 1 {
            return Err(EncodeParamsError::Codec(Box::new(
                zencodec::UnsupportedOperation::AnimationEncode,
            )));
        }
        let mut adjustments = self.options.adjustments.clone();
        if self.options.snapped_decode_request.is_some() {
            adjustments.push(ResolutionAdjustment::Snapped {
                axis: ResolutionAxis::DecodeComplexity,
                detail: "TIFF supports Fastest and combined Normal/Unconstrained",
            });
        }
        let config = self.resolved_config(image, |adj| adjustments.push(adj))?;
        let method = config.compression;
        let decode = method.decode_option();
        // Pack the finite resolved state without collisions. TIFF's automatic
        // strip layout is determined by compression and the fixed input.
        let predictor = config.effective_predictor(image.pixel_format()).to_u16();
        let fingerprint = (u64::from(method.effort_tier()) << 3)
            | (u64::from(predictor) << 1)
            | u64::from(config.big_tiff);

        let mut point = OperatingPoint::new(decode.tier())
            .with_resolved_fingerprint(fingerprint)
            .with_effective_fidelity(Fidelity::Lossless)
            .with_effective_effort(method.fixed_effort())
            .with_effective_native_effort(i32::from(method.effort_tier()))
            .with_decode_cost(method.decode_cost())
            .with_relative_file_size(relative_size(&config, image))
            .with_resolved_custom(
                TiffCustomParams::new()
                    .with_compression(method)
                    .with_predictor(config.predictor)
                    .with_big_tiff(config.big_tiff),
            )
            .with_adjustments(adjustments);
        if let Some(effort) = self.options.effort {
            point = point.with_requested_effort(effort);
        }
        if let Some(tier) = self.options.requested_decode_complexity() {
            point = point.with_requested_decode_complexity(tier);
        }
        if let Some(fidelity) = self.options.requested_fidelity {
            point = point.with_requested_fidelity(fidelity);
        }
        Ok(point)
    }
}

fn is_supported_tier(tier: DecodeComplexity) -> bool {
    matches!(
        tier,
        DecodeComplexity::Fastest | DecodeComplexity::Normal | DecodeComplexity::Unconstrained
    )
}

fn validate_effort(effort: Effort, policy: ConflictPolicy) -> Result<(), EffortError> {
    effort.validate()?;
    match effort {
        Effort::Fixed(level) | Effort::Adaptive(level)
            if level <= 1.0 || policy == ConflictPolicy::SnapToSupported =>
        {
            Ok(())
        }
        Effort::CodecSpecific(tier) if (EFFORT_RANGE[0]..=EFFORT_RANGE[1]).contains(&tier) => {
            Ok(())
        }
        _ => Err(EffortError::Unsupported),
    }
}

fn method_for_effort(
    effort: Effort,
    image: Option<&ImageCharacteristics>,
    fastest: bool,
    policy: ConflictPolicy,
) -> Result<Option<Compression>, EffortError> {
    let level = match effort {
        Effort::Fixed(level) => level.min(1.0),
        Effort::Adaptive(base) => {
            let Some(image) = image else { return Ok(None) };
            Effort::adaptive_level_for_image(base.min(1.0), image)
        }
        Effort::CodecSpecific(tier) => {
            let (native, _) = *usize::try_from(tier)
                .ok()
                .and_then(|tier| STOPS.get(tier))
                .ok_or(EffortError::Unsupported)?;
            if (!native.compiled() || (fastest && !native.fast_decode()))
                && policy != ConflictPolicy::SnapToSupported
            {
                return Err(EffortError::Unsupported);
            }
            return Ok(Some(nearest_compression(tier, fastest)));
        }
        _ => return Err(EffortError::Unsupported),
    };
    let available = |method: Compression| method.compiled() && (!fastest || method.fast_decode());
    let target = Effort::map_level_to_range(level, EFFORT_RANGE);
    let (method, _) = STOPS[target as usize];
    if available(method) {
        return Ok(Some(method));
    }
    let closest = STOPS
        .iter()
        .rev()
        .map(|&(method, _)| method)
        .filter(|&method| available(method))
        .min_by(|&left, &right| {
            let distance = |method: Compression| {
                (level
                    - Effort::normalize_from_range(i32::from(method.effort_tier()), EFFORT_RANGE))
                .abs()
            };
            distance(left).total_cmp(&distance(right))
        });
    Ok(closest)
}

fn nearest_compression(target: i32, fastest: bool) -> Compression {
    STOPS
        .iter()
        .rev()
        .map(|&(method, _)| method)
        .filter(|&method| method.compiled() && (!fastest || method.fast_decode()))
        .min_by_key(|&method| (target - i32::from(method.effort_tier())).abs())
        .expect("uncompressed TIFF is always available")
}

/// Rough packed-size model. Byte RLE helps single-channel graphic/text data.
/// Other compressed sizes vary with content and sample prediction. Include
/// directory and strip overhead so tiny images and one-row PackBits compare
/// against the same default TIFF baseline.
fn relative_size(config: &TiffEncodeConfig, image: &ImageCharacteristics) -> f32 {
    let layout = image.pixel_format().layout();
    let input_row = u64::from(image.width().max(1)) * layout.bytes_per_pixel() as u64;
    let row_bytes = (f64::from(image.width().max(1))
        * layout.channels() as f64
        * f64::from(layout.effective_bits())
        / 8.0)
        .ceil();
    let height = f64::from(image.height().max(1));
    let flat = matches!(
        image.content_class(),
        Some(ContentClass::Graphic | ContentClass::Text)
    );
    let size = |config: &TiffEncodeConfig| {
        let predicted =
            config.effective_predictor(image.pixel_format()) != tiff::encoder::Predictor::None;
        let ratio = match config.compression {
            Compression::Uncompressed => 1.0,
            Compression::PackBits if flat && layout.order() == ChannelOrder::Gray => 0.55,
            Compression::PackBits => 1.01,
            Compression::Lzw if flat => 0.35,
            Compression::Lzw if predicted => 0.75,
            Compression::Lzw => 1.0,
            Compression::Deflate if flat => 0.25,
            Compression::Deflate if predicted => 0.65,
            Compression::Deflate => 0.85,
        };
        let rows_per_strip =
            f64::from(crate::encode::strip_rows(config, input_row, image.height()));
        let (directory, strip_entry) = if config.big_tiff {
            (320.0, 16.0)
        } else {
            (200.0, 8.0)
        };
        directory + strip_entry * (height / rows_per_strip).ceil() + row_bytes * height * ratio
    };
    let baseline = TiffEncodeConfig::default().with_compression(DEFAULT_COMPRESSION);
    (size(config) / size(&baseline)) as f32
}
