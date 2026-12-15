#![cfg(feature = "zencodec")]
#![allow(deprecated)] // Keep the inspector compatible with tiff 0.11.3.

use crate::tiff;
use std::io::Cursor;

use enough::Unstoppable;
use tiff::decoder::Decoder;
use tiff::tags::Tag;
use zencodec::encode::{
    ConflictPolicy, CustomCodecParams, CustomParamsError, DecodeComplexity, DecodeComplexityError,
    DynEncoderConfig, Effort, EffortError, EncodeParams, EncodeParamsError, EncoderConfig,
    Fidelity, ParamsRejectionStage, ResolutionAdjustment, ResolutionAxis, custom_params_eq,
    enumerate_dyn_operating_points_with, enumerate_operating_points_with, select_dyn_encode_params,
    select_encode_params,
};
use zencodec::estimate::{ComputeEnvironment, ContentClass, ImageCharacteristics};
use zencodec::{CodecSet, ImageFormat};
use zenpixels::{
    AlphaMode, ChannelOrder, ColorSpace, PixelBuf, PixelFormat, SampleLayout, SampleType,
};
use zentiff::codec::{TiffCustomParams, TiffEncoderCodecConfig};
use zentiff::{Compression, Predictor, TiffDecodeConfig, TiffEncodeConfig};

fn fixture() -> PixelBuf {
    let (width, height) = (97, 53);
    let data = (0..height)
        .flat_map(|y| {
            (0..width).flat_map(move |x| {
                let value = ((x / 11 * 39 + y / 6 * 17) % 256) as u8;
                [value, value, value.wrapping_add((y % 17) as u8)]
            })
        })
        .collect();
    PixelBuf::from_typed(data, width, height, PixelFormat::RGB8_SRGB).unwrap()
}

fn image(buf: &PixelBuf) -> ImageCharacteristics {
    let view = buf.as_view();
    ImageCharacteristics::new(view.width(), view.height(), view.format().clone())
}

fn native_stop(config: &TiffEncoderCodecConfig, image: &ImageCharacteristics) -> i32 {
    config
        .try_resolve_operating_point(image)
        .unwrap()
        .effective_native_effort()
        .unwrap()
}

#[test]
fn effort_stops_are_compiled_compression_modes_and_adaptive_uses_geometry() {
    let config = TiffEncoderCodecConfig::new();
    let image = image(&fixture());
    let support = config.supported_efforts();
    let mut expected = vec![0, 1];
    if cfg!(feature = "lzw") {
        expected.push(2);
    }
    if cfg!(feature = "deflate") {
        expected.push(3);
    }
    assert_eq!(
        support
            .steps()
            .iter()
            .map(|s| s.native_effort().unwrap())
            .collect::<Vec<_>>(),
        expected
    );
    assert!(support.supports_adaptive());
    assert!(!support.supports_work_budget());
    assert!(support.steps().iter().all(|step| !step.is_archival()));
    let last = *expected.last().unwrap();
    assert_eq!(
        support.native_range(),
        ((last + 1) as usize == expected.len()).then_some([0, last])
    );
    for step in support.steps() {
        for input in [
            step.effort(),
            Effort::codec_specific(step.native_effort().unwrap()),
        ] {
            let tuned = config.clone().try_with_effort(input).unwrap();
            assert_eq!(tuned.effort(), Some(input));
            assert_eq!(native_stop(&tuned, &image), step.native_effort().unwrap());
            assert!(
                tuned
                    .try_resolve_operating_point(&image)
                    .unwrap()
                    .is_exact()
            );
        }
    }
    for effort in [
        Effort::fixed(f32::NAN),
        Effort::adaptive(f32::INFINITY),
        Effort::fixed(-0.1),
    ] {
        assert!(matches!(
            config.check_effort(effort),
            Err(EffortError::InvalidValue)
        ));
    }
    for effort in [
        Effort::work(100),
        Effort::ARCHIVAL,
        Effort::codec_specific(4),
    ] {
        assert!(matches!(
            config.check_effort(effort),
            Err(EffortError::Unsupported)
        ));
    }

    let adaptive = config.try_with_effort(Effort::adaptive(0.25)).unwrap();
    let small = adaptive.try_resolve_operating_point(&image).unwrap();
    let large_image = ImageCharacteristics::new(4000, 4000, PixelFormat::RGB8_SRGB);
    let large = adaptive.try_resolve_operating_point(&large_image).unwrap();
    assert!(small.effective_native_effort() > large.effective_native_effort());
    assert_eq!(large.effective_native_effort(), Some(0));
    assert!(!small.is_exact());
    assert!(matches!(
        small.adjustments(),
        [ResolutionAdjustment::Snapped {
            axis: ResolutionAxis::Effort,
            ..
        }]
    ));
    let archived = EncodeParams::new()
        .with_effort(Effort::adaptive(1.5))
        .with_conflict_policy(ConflictPolicy::SnapToSupported);
    let point = adaptive
        .try_resolve_operating_point_with(&archived, &large_image)
        .unwrap();
    assert!(matches!(
        point.adjustments(),
        [
            ResolutionAdjustment::Clamped {
                axis: ResolutionAxis::Effort,
                ..
            },
            ResolutionAdjustment::Snapped {
                axis: ResolutionAxis::Effort,
                ..
            }
        ]
    ));
    let buf = fixture();
    assert_eq!(
        adaptive.clone().encode(buf.as_view()).unwrap().data(),
        adaptive
            .clone()
            .try_with_params(&small.apply_to_params(&EncodeParams::new()))
            .unwrap()
            .encode(buf.as_view())
            .unwrap()
            .data()
    );
}

#[test]
fn decode_tiers_describe_the_emitted_method() {
    let buf = fixture();
    let image = image(&buf);
    let config = TiffEncoderCodecConfig::new();
    let options = config.supported_decode_complexities();
    assert_eq!(options[0].tier(), DecodeComplexity::Fastest);
    let normal = options.last().unwrap();
    assert!(normal.matches(DecodeComplexity::Normal));
    assert!(normal.matches(DecodeComplexity::Unconstrained));
    if cfg!(any(feature = "lzw", feature = "deflate")) {
        assert_eq!(options.len(), 2);
        assert!(normal.decode_cost() > options[0].decode_cost());
    }
    assert!(matches!(
        config.check_decode_complexity(DecodeComplexity::Fast),
        Err(DecodeComplexityError::Unsupported)
    ));
    let fast = config
        .clone()
        .try_with_decode_complexity(DecodeComplexity::Fastest)
        .unwrap();
    assert_eq!(fast.decode_complexity(), Some(DecodeComplexity::Fastest));
    assert_eq!(fast.supported_efforts().steps().len(), 2);
    assert_eq!(native_stop(&fast, &image), 0);
    if let Some(slow) = config
        .supported_efforts()
        .steps()
        .last()
        .and_then(|step| step.native_effort().filter(|&tier| tier > 1))
    {
        assert!(matches!(
            fast.check_effort(Effort::codec_specific(slow)),
            Err(EffortError::Unsupported)
        ));
        let params = EncodeParams::new()
            .with_decode_complexity(DecodeComplexity::Fastest)
            .with_effort(Effort::codec_specific(slow))
            .with_conflict_policy(ConflictPolicy::SnapToSupported);
        let point = config
            .try_resolve_operating_point_with(&params, &image)
            .unwrap();
        assert_eq!(point.effective_native_effort(), Some(1));
        assert!(!point.is_exact());
    }
    let bytes = fast.encode(buf.as_view()).unwrap();
    let mut reader = Decoder::new(Cursor::new(bytes.data())).unwrap();
    assert_eq!(reader.get_tag_unsigned::<u16>(Tag::Compression).unwrap(), 1);

    let packbits = config
        .clone()
        .try_with_effort(Effort::codec_specific(1))
        .unwrap();
    let options = packbits.supported_decode_complexities();
    assert_eq!(options.len(), 1);
    assert!(options[0].matches(DecodeComplexity::Normal));
    assert!(options[0].matches(DecodeComplexity::Unconstrained));
    assert_eq!(options[0].label(), "PackBits");
    let params = EncodeParams::new()
        .with_decode_complexity(DecodeComplexity::Fast)
        .with_conflict_policy(ConflictPolicy::SnapToSupported);
    let point = config
        .try_resolve_operating_point_with(&params, &image)
        .unwrap();
    assert_eq!(
        point.requested_decode_complexity(),
        Some(DecodeComplexity::Fast)
    );
    assert!(matches!(
        point.adjustments(),
        [ResolutionAdjustment::Snapped {
            axis: ResolutionAxis::DecodeComplexity,
            ..
        }]
    ));
}

#[derive(Debug, PartialEq)]
struct Foreign;

impl CustomCodecParams for Foreign {
    fn format(&self) -> ImageFormat {
        ImageFormat::Tiff
    }

    fn dyn_eq(&self, other: &dyn CustomCodecParams) -> bool {
        custom_params_eq(self, other)
    }
}

#[test]
fn conflict_policies_choose_known_winners_and_refuse_foreign_params() {
    let config = TiffEncoderCodecConfig::new();
    let buf = fixture();
    let image = image(&buf);
    let custom = TiffCustomParams::new()
        .with_compression(Compression::PackBits)
        .with_predictor(Predictor::None)
        .with_big_tiff(true);
    assert!(custom.dyn_eq(&custom));
    assert_eq!(custom.format(), ImageFormat::Tiff);
    assert_eq!(custom.compression(), Some(Compression::PackBits));
    assert_eq!(custom.predictor(), Some(Predictor::None));
    assert_eq!(custom.big_tiff(), Some(true));
    let clash = EncodeParams::new()
        .with_effort(Effort::FASTEST)
        .with_custom(custom);
    assert!(matches!(
        config.check_params(&clash),
        Err(EncodeParamsError::Custom(CustomParamsError::Conflict {
            axis: ResolutionAxis::Effort,
            ..
        }))
    ));
    for (policy, expected) in [
        (ConflictPolicy::PreferStandard, Compression::Uncompressed),
        (ConflictPolicy::PreferCustom, Compression::PackBits),
        (ConflictPolicy::SnapToSupported, Compression::Uncompressed),
    ] {
        let params = clash.clone().with_conflict_policy(policy);
        let point = config
            .try_resolve_operating_point_with(&params, &image)
            .unwrap();
        let resolved = point.resolved_custom_as::<TiffCustomParams>().unwrap();
        assert_eq!(*resolved, custom.with_compression(expected));
        assert!(point.adjustments().iter().any(|adj| match adj {
            ResolutionAdjustment::CustomOverridden {
                axis: ResolutionAxis::Effort,
                field: "compression",
                ..
            } => {
                policy != ConflictPolicy::PreferCustom
            }
            ResolutionAdjustment::StandardOverridden {
                axis: ResolutionAxis::Effort,
                ..
            } => {
                policy == ConflictPolicy::PreferCustom
            }
            _ => false,
        }));
        let replay = config
            .try_resolve_operating_point_with(&point.apply_to_params(&params), &image)
            .unwrap();
        assert!(point.collapses_with(&replay));
        let output = config
            .clone()
            .try_with_params(&params)
            .unwrap()
            .encode(buf.as_view())
            .unwrap();
        let mut reader = Decoder::new(Cursor::new(output.data())).unwrap();
        let compression_tag = if expected == Compression::PackBits {
            32773
        } else {
            1
        };
        assert_eq!(
            reader.get_tag_unsigned::<u16>(Tag::Compression).unwrap(),
            compression_tag
        );
    }

    for policy in [ConflictPolicy::Strict, ConflictPolicy::PreferCustom] {
        let params = EncodeParams::new()
            .with_custom(Foreign)
            .with_conflict_policy(policy);
        assert!(matches!(
            config.check_params(&params),
            Err(EncodeParamsError::Custom(
                CustomParamsError::ForeignType { .. }
            ))
        ));
    }
    for policy in [
        ConflictPolicy::PreferStandard,
        ConflictPolicy::SnapToSupported,
    ] {
        let params = EncodeParams::new()
            .with_custom(Foreign)
            .with_conflict_policy(policy);
        let point = config
            .try_resolve_operating_point_with(&params, &image)
            .unwrap();
        assert!(matches!(
            point.adjustments(),
            [ResolutionAdjustment::IgnoredForeignCustom { .. }]
        ));
    }
    if cfg!(feature = "lzw") {
        let params = EncodeParams::new()
            .with_decode_complexity(DecodeComplexity::Fastest)
            .with_custom(TiffCustomParams::new().with_compression(Compression::Lzw));
        assert!(matches!(
            config.check_params(&params),
            Err(EncodeParamsError::Custom(CustomParamsError::Conflict {
                axis: ResolutionAxis::DecodeComplexity,
                ..
            }))
        ));
        let point = config
            .try_resolve_operating_point_with(
                &params.with_conflict_policy(ConflictPolicy::PreferCustom),
                &image,
            )
            .unwrap();
        assert_eq!(
            point.effective_decode_complexity(),
            DecodeComplexity::Unconstrained
        );
        assert!(matches!(
            point.adjustments(),
            [ResolutionAdjustment::StandardOverridden {
                axis: ResolutionAxis::DecodeComplexity,
                ..
            }]
        ));
    }
}

#[test]
fn alpha_streaming_fidelity_and_out_of_range_effort_are_checked() {
    let config = TiffEncoderCodecConfig::new();
    let image = image(&fixture());
    let alpha = EncodeParams::new().with_alpha_quality(80.0);
    assert!(matches!(
        config.check_params(&alpha),
        Err(EncodeParamsError::UnsupportedKnob {
            axis: ResolutionAxis::AlphaQuality,
            ..
        })
    ));
    for policy in [ConflictPolicy::Strict, ConflictPolicy::SnapToSupported] {
        for quality in [f32::NAN, f32::INFINITY, -1.0, 101.0] {
            let invalid = EncodeParams::new()
                .with_alpha_quality(quality)
                .with_conflict_policy(policy);
            assert!(matches!(
                config.check_params(&invalid),
                Err(EncodeParamsError::InvalidValue {
                    axis: ResolutionAxis::AlphaQuality,
                    ..
                })
            ));
        }
    }
    let advisory = EncodeParams::new().with_prefer_streaming(true);
    let point = config
        .try_resolve_operating_point_with(&advisory, &image)
        .unwrap();
    assert!(matches!(
        point.adjustments(),
        [ResolutionAdjustment::IgnoredUnsupported {
            axis: ResolutionAxis::Streaming,
            ..
        }]
    ));
    let snapped = alpha
        .with_effort(Effort::ARCHIVAL)
        .with_conflict_policy(ConflictPolicy::SnapToSupported);
    let point = config
        .try_resolve_operating_point_with(&snapped, &image)
        .unwrap();
    assert_eq!(point.effective_fidelity(), Some(Fidelity::Lossless));
    assert!(point.adjustments().iter().any(|adj| matches!(
        adj,
        ResolutionAdjustment::IgnoredUnsupported {
            axis: ResolutionAxis::AlphaQuality,
            ..
        }
    )));
    assert!(point.adjustments().iter().any(|adj| matches!(
        adj,
        ResolutionAdjustment::Clamped {
            axis: ResolutionAxis::Effort,
            ..
        }
    )));
    assert!(matches!(
        config.check_params(&EncodeParams::new().with_fidelity(Fidelity::codec_quality(75.0))),
        Err(EncodeParamsError::Fidelity(_))
    ));
    let dual = EncodeParams::new()
        .with_generic_effort(1)
        .with_effort(Effort::FASTEST);
    assert!(matches!(
        config.check_params(&dual),
        Err(EncodeParamsError::Custom(CustomParamsError::Conflict {
            axis: ResolutionAxis::Effort,
            ..
        }))
    ));
    let overridden = config
        .try_resolve_operating_point_with(
            &dual.with_conflict_policy(ConflictPolicy::PreferStandard),
            &image,
        )
        .unwrap();
    assert_eq!(overridden.effective_native_effort(), Some(0));
    assert!(matches!(
        overridden.adjustments(),
        [ResolutionAdjustment::StandardOverridden {
            axis: ResolutionAxis::Effort,
            ..
        }]
    ));
}

#[test]
fn real_tags_bytes_and_pixels_match_every_resolved_cell_and_replay() {
    let buf = fixture();
    let image = image(&buf);
    let config = TiffEncoderCodecConfig::new();
    let erased: &dyn DynEncoderConfig = &config;
    let oracle_dir = std::env::var_os("TIFF_EFFORT_ORACLE_OUT").map(std::path::PathBuf::from);
    let input_bytes = buf.as_view().as_contiguous_bytes().unwrap();
    if let Some(dir) = &oracle_dir {
        std::fs::create_dir(dir).unwrap();
        std::fs::write(dir.join("expected.rgb"), input_bytes).unwrap();
    }
    let mut seen = std::collections::HashMap::new();
    for step in config.supported_efforts().steps() {
        let compression = step.native_effort().unwrap();
        let tag = [1, 32773, 5, 8][compression as usize];
        for predictor in [Predictor::None, Predictor::Horizontal] {
            for big in [false, true] {
                let params = EncodeParams::new()
                    .with_effort(step.effort())
                    .with_decode_complexity(DecodeComplexity::Normal)
                    .with_custom(
                        TiffCustomParams::new()
                            .with_predictor(predictor)
                            .with_big_tiff(big),
                    );
                let point = config
                    .try_resolve_operating_point_with(&params, &image)
                    .unwrap();
                assert_eq!(
                    erased
                        .resolve_operating_point_with(&params, &image)
                        .unwrap(),
                    point
                );
                let rank = point.effective_native_effort().unwrap();
                assert_eq!(rank, compression);
                let predicted = compression >= 2 && predictor == Predictor::Horizontal;
                assert_eq!(
                    point.is_exact(),
                    compression >= 2 || predictor == Predictor::None
                );
                assert!(point.relative_file_size().unwrap() > 0.0);
                let concrete = params
                    .apply(config.clone())
                    .unwrap()
                    .encode(buf.as_view())
                    .unwrap();
                let bytes = concrete.data();
                let replay = point.apply_to_params(&params);
                let erased_replay = erased
                    .dyn_job_with(&replay)
                    .unwrap()
                    .encode(buf.as_view())
                    .unwrap();
                assert_eq!(erased_replay.data(), bytes);
                let resolved_replay = config
                    .try_resolve_operating_point_with(&replay, &image)
                    .unwrap();
                assert!(point.collapses_with(&resolved_replay));
                let fingerprint = point.resolved_fingerprint().unwrap();
                let mut decoder = Decoder::new(Cursor::new(bytes)).unwrap();
                assert_eq!(
                    decoder.get_tag_unsigned::<u16>(Tag::Compression).unwrap(),
                    tag
                );
                assert_eq!(
                    decoder.get_tag_unsigned::<u16>(Tag::Predictor).unwrap(),
                    if predicted { 2 } else { 1 }
                );
                let rows = decoder.get_tag_unsigned::<u32>(Tag::RowsPerStrip).unwrap();
                assert_eq!(
                    rows,
                    if compression == 1 {
                        1
                    } else {
                        1_000_000u32.div_ceil(97 * 3)
                    }
                );
                let magic = if &bytes[..2] == b"II" {
                    u16::from_le_bytes([bytes[2], bytes[3]])
                } else {
                    u16::from_be_bytes([bytes[2], bytes[3]])
                };
                assert_eq!(magic, if big { 43 } else { 42 });
                let decoded =
                    zentiff::decode(bytes, &TiffDecodeConfig::default(), &Unstoppable).unwrap();
                assert_eq!(
                    decoded.pixels.as_view().as_contiguous_bytes().unwrap(),
                    input_bytes
                );
                let cell = (tag, predicted, big);
                if let Some((prev_cell, prev_bytes)) =
                    seen.insert(fingerprint, (cell, bytes.to_vec()))
                {
                    assert_eq!(prev_cell, cell);
                    assert_eq!(prev_bytes, bytes);
                }
                if let Some(dir) = &oracle_dir {
                    std::fs::write(dir.join(format!("{tag}-{predicted}-{big}.tif")), bytes)
                        .unwrap();
                }
            }
        }
    }
    assert_eq!(
        seen.len(),
        4 + (config.supported_efforts().steps().len() - 2) * 4
    );
}

#[test]
fn predictor_fingerprint_follows_float_and_grayscale_alpha_pixels() {
    let Some(compression) = zentiff::sweep::compiled_compressions()
        .into_iter()
        .find(|method| matches!(method, Compression::Lzw | Compression::Deflate))
    else {
        return; // Both predictor-bearing codecs are excluded in this feature matrix.
    };
    let config =
        TiffEncoderCodecConfig::from_config(TiffEncodeConfig::new().with_compression(compression));
    let gray_alpha = PixelFormat::new(
        SampleLayout::new(SampleType::F32, ChannelOrder::GrayAlpha),
        ColorSpace::GRAY_LINEAR.with_alpha(AlphaMode::Straight),
    )
    .unwrap();
    let no_prediction =
        EncodeParams::new().with_custom(TiffCustomParams::new().with_predictor(Predictor::None));
    let mut predicted_fingerprints = Vec::new();
    for (format, channels, predictor_tag) in [
        (PixelFormat::GRAY8_SRGB, 1usize, 2),
        (PixelFormat::GRAYF32_LINEAR, 1, 3),
        (gray_alpha, 2, 1),
    ] {
        let layout = format.layout();
        let stride = 9 * layout.bytes_per_pixel();
        let data = vec![0; stride * 4];
        let view = zenpixels::PixelView::new(&data, 7, 4, stride, &format).unwrap();
        let image = ImageCharacteristics::new(7, 4, format.clone());
        let point = config.try_resolve_operating_point(&image).unwrap();
        let unpredicted = config
            .try_resolve_operating_point_with(&no_prediction, &image)
            .unwrap();
        assert_eq!(point.collapses_with(&unpredicted), channels == 2);
        let replay = point.apply_to_params(&EncodeParams::new());
        let erased: &dyn DynEncoderConfig = &config;
        let encoded = erased
            .dyn_job_with(&replay)
            .unwrap()
            .encode(view.clone())
            .unwrap();
        assert_eq!(config.clone().encode(view).unwrap().data(), encoded.data());
        let mut decoder = Decoder::new(Cursor::new(encoded.data())).unwrap();
        assert_eq!(
            decoder.get_tag_unsigned::<u16>(Tag::Predictor).unwrap(),
            predictor_tag
        );
        let decoded =
            zentiff::decode(encoded.data(), &TiffDecodeConfig::default(), &Unstoppable).unwrap();
        assert_eq!(
            decoded.pixels.as_view().as_contiguous_bytes().unwrap(),
            &[0; 7 * 4 * 8][..7 * 4 * layout.bytes_per_pixel()]
        );
        predicted_fingerprints.push(point.resolved_fingerprint());
    }
    assert_ne!(predicted_fingerprints[0], predicted_fingerprints[1]);
}

#[test]
fn enumeration_selection_and_codecs_set_match_erased_and_concrete_paths() {
    let buf = fixture();
    let image = image(&buf).with_content_class(ContentClass::Graphic);
    let compute = ComputeEnvironment::conservative();
    let config = TiffEncoderCodecConfig::new();
    let erased: &dyn DynEncoderConfig = &config;
    let base = EncodeParams::new().with_fidelity(Fidelity::Lossless);
    let concrete =
        enumerate_operating_points_with(&config, &base, &image, &compute, None, None).unwrap();
    let dynamic =
        enumerate_dyn_operating_points_with(erased, &base, &image, &compute, None, None).unwrap();
    assert_eq!(concrete.len(), config.supported_efforts().steps().len());
    assert_eq!(concrete.len(), dynamic.len());
    for (a, b) in concrete.iter().zip(&dynamic) {
        assert_eq!(a.operating_point(), b.operating_point());
        assert_eq!(a.collapsed_pairs(), b.collapsed_pairs());
        assert_eq!(a.estimate(), b.estimate());
    }

    let valid = base
        .with_effort(Effort::adaptive(0.45))
        .with_custom(TiffCustomParams::new().with_big_tiff(true));
    let prefs = [
        EncodeParams::new().with_effort(Effort::work(100)),
        EncodeParams::new().with_alpha_quality(60.0),
        valid,
    ];
    let concrete = select_encode_params(&config, &prefs, &image, &compute, None, None).unwrap();
    let dynamic = select_dyn_encode_params(erased, &prefs, &image, &compute, None, None).unwrap();
    assert_eq!(concrete.index(), 2);
    assert_eq!(dynamic.index(), concrete.index());
    assert_eq!(dynamic.operating_point(), concrete.operating_point());
    assert_eq!(dynamic.prior_rejections().len(), 2);
    for (index, (a, b)) in concrete
        .prior_rejections()
        .iter()
        .zip(dynamic.prior_rejections())
        .enumerate()
    {
        assert_eq!(a.index, index);
        assert_eq!(a.index, b.index);
        assert_eq!(a.stage, ParamsRejectionStage::Apply);
        assert_eq!(a.stage, b.stage);
        assert_eq!(a.reason.to_string(), b.reason.to_string());
        assert!(b.encode_params_error().is_some());
    }
    let expected = concrete.into_config().encode(buf.as_view()).unwrap();
    let set = CodecSet::new().with_encoder(config.clone());
    let selected = set
        .encode_job_from(dynamic.configured().unwrap(), None)
        .unwrap()
        .encode(buf.as_view())
        .unwrap();
    let from_params = set
        .encode_with_params(ImageFormat::Tiff, &prefs[2], buf.as_view())
        .unwrap();
    assert_eq!(expected.data(), selected.data());
    assert_eq!(expected.data(), from_params.data());
}
