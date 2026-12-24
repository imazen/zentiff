use crate::tiff::encoder::{TiffEncoder, colortype};
use enough::Unstoppable;
use std::io::Cursor;
use zenpixels::{
    AlphaMode, BitPacking, ChannelOrder, ColorSpace, PixelBuf, PixelFormat, SampleLayout,
    SampleType,
};
use zentiff::{Compression, TiffDecodeConfig, TiffEncodeConfig, TiffError, decode, encode};

#[test]
fn adjacent_gray_u32_codes_survive() {
    let samples = [65536u32, 65537];
    let mut data = Vec::new();
    TiffEncoder::new(Cursor::new(&mut data))
        .unwrap()
        .write_image::<colortype::Gray32>(2, 1, &samples)
        .unwrap();
    let decoded = decode(&data, &TiffDecodeConfig::default(), &Unstoppable).unwrap();
    let view = decoded.pixels.as_view();
    assert_eq!(
        view.as_contiguous_bytes().unwrap(),
        bytemuck::cast_slice::<_, u8>(&samples),
        "{:?}",
        decoded.pixels.format()
    );
    assert_eq!(decoded.pixels.format().layout().sample(), SampleType::U32);
}

const TYPES: [SampleType; 11] = {
    use SampleType::*;
    [U8, U16, U32, U64, I8, I16, I32, I64, F16, F32, F64]
};

fn native() -> TiffDecodeConfig {
    TiffDecodeConfig::default().with_native_samples(true)
}

fn words(sample: SampleType) -> Vec<u8> {
    let bits = sample.bits();
    let sign = 1u64 << (bits - 1);
    let nan = match sample {
        SampleType::F16 => 0x7e55,
        SampleType::F32 => 0x7fc0_0123,
        SampleType::F64 => 0x7ff8_0000_0000_0123,
        _ => 0x0123_4567_89ab_cdef,
    };
    [0, 1, sign, sign - 1, sign + 1, u64::MAX, nan, nan + 1]
        .into_iter()
        .flat_map(|v| {
            (0..sample.byte_size()).map(move |i| {
                let index = if cfg!(target_endian = "little") {
                    i
                } else {
                    8 - sample.byte_size() + i
                };
                v.to_ne_bytes()[index]
            })
        })
        .collect()
}

#[test]
fn numeric_roundtrips() {
    use ChannelOrder::*;
    for sample in TYPES {
        for order in [Gray, GrayAlpha, Rgb, Rgba, Cmyk, Cmyka] {
            let alpha = if order.has_alpha_slot() {
                AlphaMode::Premultiplied
            } else {
                AlphaMode::None
            };
            let color = if order.is_gray_family() {
                ColorSpace::GRAY_SRGB.with_alpha(alpha)
            } else if order.is_cmyk_family() {
                ColorSpace::cmyk(false, alpha, None)
            } else {
                ColorSpace::SRGB.with_alpha(alpha)
            };
            let layout = SampleLayout::new(sample, order);
            let format = PixelFormat::new(layout, color).unwrap();
            let raw = words(sample).repeat(order.channels());
            let pixels = PixelBuf::from_bytes(raw.clone(), 4, 2, format).unwrap();
            for (big, compression) in [(false, Compression::Uncompressed), (true, Compression::Lzw)]
            {
                if !cfg!(feature = "lzw") && big {
                    continue;
                }
                let config = TiffEncodeConfig::new()
                    .with_compression(compression)
                    .with_big_tiff(big);
                let data = encode(&pixels.as_view(), &config, &Unstoppable).unwrap();
                let info = zentiff::probe(&data).unwrap();
                assert_eq!(info.bit_depth, sample.bits());
                assert_eq!(info.is_float, sample.is_float());
                assert_eq!(info.is_signed, sample.is_integer() && sample.is_signed());
                assert_eq!(info.channels as usize, order.channels());
                let output = decode(&data, &native(), &Unstoppable)
                    .unwrap_or_else(|e| panic!("{sample:?} {order:?} {big}: {e}"));
                assert_eq!(output.pixels.format().layout(), layout);
                assert_eq!(output.pixels.format().color().alpha(), alpha);
                assert_eq!(
                    output.pixels.as_view().as_contiguous_bytes().unwrap(),
                    raw,
                    "{sample:?} {order:?} {big}"
                );
                if let Some(dir) = std::env::var_os("ZENTIFF_NATIVE_ORACLE_DIR") {
                    let path =
                        std::path::Path::new(&dir).join(format!("{sample:?}-{order:?}-{big}"));
                    std::fs::write(path.with_extension("tif"), data).unwrap();
                    std::fs::write(path.with_extension("raw"), &raw).unwrap();
                }
            }
        }
    }
}

// Hand-built big-endian file. Each plane is a separate strip, with a
// single BitsPerSample and SampleFormat applying to all samples.
fn fixture(bits: u8, kind: u16, planes: u16, width: u32, payload: &[u8]) -> Vec<u8> {
    let short = |n: u16| u32::from(n) << 16;
    let per_plane = payload.len() as u32 / u32::from(planes);
    let start = 8 + 2 + 12 * 12 + 4;
    let table = u32::from(planes) * 4;
    let mut bytes = b"MM\0*\0\0\0\x08\0\x0c".to_vec();
    for (tag, ty, count, value) in [
        (256u16, 4u16, 1u32, width),
        (257, 4, 1, 1),
        (258, 3, 1, short(bits as u16)),
        (259, 3, 1, short(1)),
        (262, 3, 1, short(if planes == 3 { 2 } else { 1 })),
        (273, 4, planes as u32, start),
        (274, 3, 1, short(6)),
        (277, 3, 1, short(planes)),
        (278, 4, 1, 1),
        (
            279,
            4,
            planes as u32,
            if planes == 1 {
                per_plane
            } else {
                start + table
            },
        ),
        (284, 3, 1, short(if planes == 1 { 1 } else { 2 })),
        (339, 3, 1, short(kind)),
    ] {
        bytes.extend(tag.to_be_bytes());
        bytes.extend(ty.to_be_bytes());
        bytes.extend(count.to_be_bytes());
        bytes.extend(value.to_be_bytes());
    }
    bytes.extend([0; 4]);
    if planes > 1 {
        for i in 0..planes as u32 {
            bytes.extend((start + 2 * table + i * per_plane).to_be_bytes());
        }
        for _ in 0..planes {
            bytes.extend(per_plane.to_be_bytes());
        }
    }
    bytes.extend(payload);
    bytes
}

#[test]
fn planar_big_endian_samples_interleave_without_conversion() {
    for sample in TYPES {
        let kind = if sample.is_float() {
            3
        } else if sample.is_signed() {
            2
        } else {
            1
        };
        let raw = words(sample);
        let codes: Vec<_> = raw.chunks_exact(sample.byte_size()).collect();
        let mut payload = Vec::new();
        for code in &codes[..6] {
            if cfg!(target_endian = "little") {
                payload.extend(code.iter().rev());
            } else {
                payload.extend_from_slice(code);
            }
        }
        let data = fixture(sample.bits(), kind, 3, 2, &payload);
        let expected = [codes[0], codes[2], codes[4], codes[1], codes[3], codes[5]].concat();
        let output = decode(&data, &native(), &Unstoppable).unwrap();
        assert_eq!(
            output.pixels.format().layout(),
            SampleLayout::new(sample, ChannelOrder::Rgb)
        );
        assert_eq!(
            output.pixels.as_view().as_contiguous_bytes().unwrap(),
            expected,
            "{sample:?}"
        );
        #[cfg(feature = "zencodec")]
        {
            use zencodec::OrientationHint;
            use zencodec::decode::{Decode, DecodeJob, DecoderConfig};
            let job = zentiff::codec::TiffDecoderCodecConfig::from_config(native())
                .job()
                .with_orientation(OrientationHint::Correct);
            let info = job.output_info(&data).unwrap();
            assert_eq!(info.native_format, *output.pixels.format());
            assert_eq!((info.width, info.height), (1, 2));
            let decoded = job
                .decoder(std::borrow::Cow::Borrowed(&data), &[])
                .unwrap()
                .decode()
                .unwrap();
            assert_eq!(decoded.pixels().format(), &info.native_format);
            let (first, second) = expected.split_at(3 * sample.byte_size());
            assert_eq!(decoded.pixels().row(0), first);
            assert_eq!(decoded.pixels().row(1), second);
        }
    }
}

#[test]
fn short_codes_are_right_aligned_or_refused() {
    for bits in [1, 2, 4, 6, 10, 12, 14, 17, 20, 24, 31] {
        let mask = (1u32 << bits) - 1;
        let values = [mask, 1, mask - 1];
        let mut packed = vec![0; (3 * bits as usize).div_ceil(8)];
        for (i, bit) in values
            .iter()
            .flat_map(|&v| (0..bits).rev().map(move |n| (v >> n) as u8 & 1))
            .enumerate()
        {
            packed[i / 8] |= bit << (7 - i % 8);
        }
        let data = fixture(bits, 1, 1, 3, &packed);
        let output =
            decode(&data, &native(), &Unstoppable).unwrap_or_else(|e| panic!("{bits} bits: {e}"));
        let layout = output.pixels.format().layout();
        assert_eq!(layout.packing(), BitPacking::lsb(bits).unwrap());
        let expected = match bits {
            1..=7 => values.map(|v| v as u8).to_vec(),
            9..=15 => values.map(|v| (v as u16).to_ne_bytes()).concat(),
            _ => values.map(u32::to_ne_bytes).concat(),
        };
        assert_eq!(
            output.pixels.as_view().as_contiguous_bytes().unwrap(),
            expected,
            "{bits} bits"
        );
        let config = if cfg!(feature = "lzw") {
            TiffEncodeConfig::new()
        } else {
            uncompressed()
        };
        let file = encode(&output.pixels.as_view(), &config, &Unstoppable).unwrap();
        let again = decode(&file, &native(), &Unstoppable).unwrap();
        assert_eq!(again.info.bit_depth, bits);
        assert_eq!(again.pixels.format().layout(), layout);
        assert_eq!(again.pixels.as_view().row(0), expected);
        let signed = fixture(bits, 2, 1, 3, &packed);
        assert!(matches!(
            decode(&signed, &native(), &Unstoppable)
                .unwrap_err()
                .error(),
            TiffError::UnsupportedFeature(_)
        ));
    }
}

#[test]
fn multiband_and_insufficient_memory_are_refused() {
    for planes in [2, 4, 5] {
        let file = fixture(8, 1, planes, 1, &vec![42; planes as usize]);
        assert!(matches!(
            decode(&file, &native(), &Unstoppable).unwrap_err().error(),
            TiffError::UnsupportedFeature(_)
        ));
    }
    let file = fixture(64, 1, 3, 2, &[0; 48]);
    let config = native().with_max_memory((1 << 19) + 95);
    assert!(matches!(
        decode(&file, &config, &Unstoppable).unwrap_err().error(),
        TiffError::LimitExceeded(_)
    ));
}

#[cfg(feature = "collections")]
#[test]
fn page_region_and_metadata_keep_associated_alpha() {
    use zencodec::{
        ImageFormat, SharedPulse,
        collection::{
            Collection, CollectionFactory, CollectionOpenContext, Composition, ImageRequest,
        },
        source::{ReadAtShim, SliceReadAt},
    };
    use zentiff::collection::{TiffCollectionFactory, encode_pages};
    for sample in TYPES {
        let layout = SampleLayout::new(sample, ChannelOrder::GrayAlpha);
        let format = PixelFormat::new(
            layout,
            ColorSpace::GRAY_SRGB.with_alpha(AlphaMode::Premultiplied),
        )
        .unwrap();
        let raw = words(sample);
        let input = PixelBuf::from_bytes(raw.clone(), 2, 2, format).unwrap();
        let config = TiffEncodeConfig::new().with_compression(Compression::Uncompressed);
        let data = encode(&input.as_view(), &config, &Unstoppable).unwrap();
        let mut source = ReadAtShim(SliceReadAt::new(&data));
        let mut pages = TiffCollectionFactory::new()
            .with_native_samples(true)
            .open_with(
                &mut source,
                CollectionOpenContext::new(
                    ImageFormat::Tiff,
                    Composition::Composited,
                    SharedPulse::default(),
                ),
            )
            .unwrap();
        let mut cursor = pages.images().unwrap();
        let id = pages.next(&mut cursor).unwrap().unwrap();
        let image = pages.decode(&id, &ImageRequest::new()).unwrap();
        let output = encode_pages([Ok(image)], &config, &Unstoppable).unwrap();
        let decoded = decode(&output, &native(), &Unstoppable).unwrap();
        assert_eq!(decoded.pixels.format().layout(), layout);
        assert_eq!(decoded.info.extra_samples(), [1]);
        assert_eq!(decoded.pixels.as_view().as_contiguous_bytes().unwrap(), raw);
        let region = zenpixels::PixelRect {
            x: 1,
            y: 0,
            width: 1,
            height: 2,
        };
        let crop = zentiff::decode_region(
            SliceReadAt::new(&output),
            0,
            region,
            &native(),
            &Unstoppable,
        )
        .unwrap();
        crop.with_pixels(|pixels| {
            assert_eq!(pixels.format(), decoded.pixels.format());
            let bpp = layout.bytes_per_pixel();
            assert_eq!(pixels.row(0), &raw[bpp..2 * bpp]);
            assert_eq!(pixels.row(1), &raw[3 * bpp..]);
        })
        .unwrap();
    }
}

#[test]
fn planar_subbyte_padding_is_per_plane() {
    // Three pixels per row. The low two bits in each plane are padding.
    let data = fixture(2, 1, 3, 3, &[0b00_01_10_11, 0b01_10_11_00, 0b11_00_01_10]);
    let expected = [0, 1, 3, 1, 2, 0, 2, 3, 1];
    for strict in [false, true] {
        let output = decode(&data, &native().with_native_samples(strict), &Unstoppable).unwrap();
        assert_eq!(
            output.pixels.as_view().as_contiguous_bytes().unwrap(),
            expected.map(|x| if strict { x } else { x * 85 })
        );
    }
}

#[test]
fn cancellation_during_interleave_propagates_the_reason() {
    use enough::{Stop, StopReason};
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Cancel(AtomicUsize, usize);
    impl Stop for Cancel {
        fn check(&self) -> Result<(), StopReason> {
            match self.0.fetch_add(1, Ordering::Relaxed) {
                n if n == self.1 => Err(StopReason::TimedOut),
                _ => Ok(()),
            }
        }
    }
    let data = fixture(64, 1, 3, 8193, &vec![0; 3 * 8193 * 8]);
    let stop = Cancel(AtomicUsize::new(0), 2);
    let err = decode(&data, &native(), &stop).unwrap_err();
    assert!(matches!(
        err.error(),
        TiffError::Stopped(StopReason::TimedOut)
    ));
    assert_eq!(stop.0.load(Ordering::Relaxed), 3);
    // The 8193rd pixel adds one more checkpoint while weaving planes.
    let poll_count = |file: &[u8]| {
        let stop = Cancel(AtomicUsize::new(0), usize::MAX);
        decode(file, &native(), &stop).unwrap();
        stop.0.load(Ordering::Relaxed)
    };
    let count = poll_count(&data);
    assert_eq!(
        count,
        1 + poll_count(&fixture(64, 1, 3, 8192, &vec![0; 3 * 8192 * 8]))
    );
    for at in 0..count {
        let stop = Cancel(AtomicUsize::new(0), at);
        let err = decode(&data, &native(), &stop).unwrap_err();
        assert!(matches!(
            err.error(),
            TiffError::Stopped(StopReason::TimedOut)
        ));
        assert_eq!(stop.0.load(Ordering::Relaxed), at + 1);
    }
}

#[cfg(feature = "zencodec")]
#[test]
fn adapter_advertises_and_writes_the_native_layouts() {
    use zencodec::decode::DecoderConfig;
    use zencodec::encode::{EncodeJob, Encoder, EncoderConfig};
    use zentiff::codec::{TiffDecoderCodecConfig, TiffEncoderCodecConfig};
    let encode_formats = TiffEncoderCodecConfig::supported_pixel_formats();
    let decode_formats = TiffDecoderCodecConfig::supported_pixel_formats();
    for sample in TYPES {
        for order in [
            ChannelOrder::Gray,
            ChannelOrder::GrayAlpha,
            ChannelOrder::Rgb,
            ChannelOrder::Rgba,
            ChannelOrder::Cmyk,
            ChannelOrder::Cmyka,
        ] {
            let layout = SampleLayout::new(sample, order);
            assert!(decode_formats.iter().any(|f| f.layout() == layout));
            let spec = encode_formats
                .iter()
                .find(|f| f.layout() == layout)
                .unwrap();
            let raw = words(sample).repeat(order.channels());
            let pixels = PixelBuf::from_bytes(raw.clone(), 4, 2, spec.clone()).unwrap();
            let config = TiffEncodeConfig::new().with_compression(Compression::Uncompressed);
            let file = TiffEncoderCodecConfig::from_config(config)
                .job()
                .encoder()
                .unwrap()
                .encode(pixels.as_view())
                .unwrap_or_else(|e| panic!("{layout:?}: {e}"));
            let decoded = decode(file.data(), &native(), &Unstoppable).unwrap();
            assert_eq!(decoded.pixels.format().layout(), layout);
            assert_eq!(decoded.pixels.as_view().as_contiguous_bytes().unwrap(), raw);
        }
    }
}

#[cfg(feature = "zencodec")]
#[test]
fn wide_estimates_and_output_limits_use_real_sample_widths() {
    use zencodec::decode::DecoderConfig;
    use zencodec::encode::{EncodeJob, Encoder, EncoderConfig};
    use zencodec::estimate::{ComputeEnvironment, ImageCharacteristics};
    use zentiff::codec::{TiffDecoderCodecConfig, TiffEncoderCodecConfig};
    let layout = SampleLayout::new(SampleType::F64, ChannelOrder::Rgba);
    let spec = PixelFormat::new(layout, ColorSpace::SRGB.with_alpha(AlphaMode::Straight)).unwrap();
    let image = ImageCharacteristics::new(1024, 1024, spec.clone());
    let env = ComputeEnvironment::conservative();
    let estimate =
        TiffDecoderCodecConfig::from_config(native()).estimate_decode_resources(&image, &env);
    assert!(estimate.peak_memory_bytes_est().unwrap() >= 32 << 20);
    assert!(estimate.peak_memory_bytes_max().unwrap() >= 64 << 20);
    let config = TiffEncoderCodecConfig::from_config(
        TiffEncodeConfig::new().with_compression(Compression::Uncompressed),
    );
    assert!(
        config
            .estimate_encode_resources(&image, &env)
            .peak_memory_bytes_est()
            .unwrap()
            >= 64 << 20
    );
    let pixels = PixelBuf::from_bytes(words(SampleType::F64), 2, 1, spec).unwrap();
    let limits = zencodec::ResourceLimits::none().with_max_output(63);
    assert!(
        config
            .job()
            .with_limits(limits)
            .encoder()
            .unwrap()
            .encode(pixels.as_view())
            .is_err()
    );
}

fn uncompressed() -> TiffEncodeConfig {
    TiffEncodeConfig::new().with_compression(Compression::Uncompressed)
}

#[test]
fn opaque_alpha_is_canonical_on_export() {
    for sample in TYPES {
        for (order, color) in [
            (ChannelOrder::GrayAlpha, ColorSpace::GRAY_SRGB),
            (ChannelOrder::Rgba, ColorSpace::SRGB),
            (
                ChannelOrder::Cmyka,
                ColorSpace::cmyk(false, AlphaMode::None, None),
            ),
        ] {
            let layout = SampleLayout::new(sample, order);
            let format = PixelFormat::new(layout, color.with_alpha(AlphaMode::Opaque)).unwrap();
            let mut bytes = vec![12; 2 * layout.bytes_per_pixel()];
            for px in bytes.chunks_exact_mut(layout.bytes_per_pixel()) {
                px[layout.bytes_per_pixel() - sample.byte_size()..].fill(0);
            }
            let pixels = PixelBuf::from_bytes(bytes.clone(), 2, 1, format).unwrap();
            let expected = pixels.clone().into_opaque_filled().unwrap();
            let data = encode(&pixels.as_view(), &uncompressed(), &Unstoppable).unwrap();
            let decoded = decode(&data, &native(), &Unstoppable).unwrap();
            assert_eq!(decoded.info.extra_samples(), [2]);
            assert_eq!(
                decoded.pixels.as_view().row(0),
                expected.as_view().row(0),
                "{layout:?}"
            );
            assert_eq!(pixels.as_view().row(0), bytes);
        }
    }
}

#[test]
fn pending_orientation_survives_native_reencoding() {
    for (order, color, raw) in [
        (
            ChannelOrder::Rgb,
            ColorSpace::SRGB,
            vec![12, 34, 56, 78, 90, 123],
        ),
        (
            ChannelOrder::Cmyk,
            ColorSpace::cmyk(false, AlphaMode::None, None),
            vec![12, 34, 56, 78, 90, 123, 45, 67],
        ),
        (
            ChannelOrder::Rgba,
            ColorSpace::SRGB.with_alpha(AlphaMode::Straight),
            vec![12, 34, 56, 0, 78, 90, 123, 255],
        ),
    ] {
        let format = PixelFormat::new(SampleLayout::new(SampleType::U8, order), color).unwrap();
        let mut pixels = PixelBuf::from_bytes(raw.clone(), 2, 1, format)
            .unwrap()
            .with_orientation(zenpixels::Orientation::Rotate90);
        for big in [false, true] {
            let data = encode(
                &pixels.as_view(),
                &uncompressed().with_big_tiff(big),
                &Unstoppable,
            )
            .unwrap();
            let decoded = decode(&data, &native(), &Unstoppable).unwrap();
            assert_eq!(decoded.info.orientation, Some(6));
            pixels = decoded.pixels;
            assert_eq!(
                pixels.as_view().orientation(),
                zenpixels::Orientation::Rotate90
            );
            assert_eq!(pixels.as_view().row(0), raw);
        }
    }
}

#[cfg(feature = "zencodec")]
#[test]
fn adapter_writes_one_orientation_and_clears_it_after_baking() {
    use zencodec::decode::{Decode, DecodeJob, DecoderConfig};
    use zencodec::encode::{EncodeJob, Encoder, EncoderConfig};
    use zencodec::{Metadata, MetadataPolicy, OrientationHint};
    use zenpixels::Orientation::{FlipH, Identity, Rotate90};
    use zentiff::codec::{TiffDecoderCodecConfig, TiffEncoderCodecConfig};
    let format = PixelFormat::new(
        SampleLayout::RGBA8,
        ColorSpace::SRGB.with_alpha(AlphaMode::Opaque),
    )
    .unwrap();
    let pixels = PixelBuf::from_bytes(vec![12, 34, 56, 0, 78, 90, 123, 1], 2, 1, format)
        .unwrap()
        .with_orientation(Rotate90);
    let encoder = |orientation| {
        TiffEncoderCodecConfig::from_config(uncompressed())
            .job()
            .try_with_metadata_policy(
                Metadata::none().with_orientation(orientation),
                MetadataPolicy::PreserveExact,
            )
            .unwrap()
            .encoder()
            .unwrap()
    };
    for orientation in [Identity, Rotate90] {
        let file = encoder(orientation).encode(pixels.as_view()).unwrap();
        let stored = decode(file.data(), &native(), &Unstoppable).unwrap();
        assert_eq!(
            stored.pixels.as_view().row(0),
            [12, 34, 56, 255, 78, 90, 123, 255]
        );
        assert_eq!(stored.info.orientation, Some(6));
        for (hint, size, pending) in [
            (OrientationHint::Preserve, (2, 1), Rotate90),
            (OrientationHint::Correct, (1, 2), Identity),
            (OrientationHint::ExactTransform(Identity), (2, 1), Identity),
        ] {
            let output = TiffDecoderCodecConfig::from_config(native())
                .job()
                .with_orientation(hint)
                .decoder(std::borrow::Cow::Borrowed(file.data()), &[])
                .unwrap()
                .decode()
                .unwrap();
            assert_eq!((output.width(), output.height()), size);
            assert_eq!(output.info().orientation, pending);
            assert_eq!(output.pixels().orientation(), pending);
            let again = encoder(pending).encode(output.pixels()).unwrap();
            let decoded = decode(again.data(), &native(), &Unstoppable).unwrap();
            assert_eq!(
                decoded.info.orientation,
                if pending == Identity { None } else { Some(6) }
            );
            assert_eq!(
                decoded.pixels.as_view().as_contiguous_bytes().unwrap(),
                [12, 34, 56, 255, 78, 90, 123, 255]
            );
        }
    }
    assert!(encoder(FlipH).encode(pixels.as_view()).is_err());
}

#[cfg(feature = "collections")]
#[test]
fn pages_use_current_orientation_and_opaque_samples() {
    use zencodec::image::{ImageGeometry, ImageInterpretation, ImageOutput};
    use zencodec::source::SliceReadAt;
    use zenpixels::Orientation::{FlipH, Identity, Rotate90};
    use zentiff::collection::encode_pages;

    let geometry = ImageGeometry {
        canvas_width: 2,
        canvas_height: 1,
        region: zenpixels::PixelRect {
            x: 0,
            y: 0,
            width: 2,
            height: 1,
        },
    };
    let page = |pending, current| {
        let mut facts = ImageInterpretation::packed(geometry, current);
        facts
            .source_details
            .insert(zencodec::Metadata::none().with_orientation(FlipH));
        let format = PixelFormat::new(
            SampleLayout::RGBA8,
            ColorSpace::SRGB.with_alpha(AlphaMode::Opaque),
        )
        .unwrap();
        let pixels = PixelBuf::from_bytes(vec![12, 34, 56, 0, 78, 90, 123, 1], 2, 1, format)
            .unwrap()
            .with_orientation(pending);
        ImageOutput::packed(pixels, Vec::new(), facts).unwrap()
    };
    let pages = [Ok(page(Rotate90, Rotate90)), Ok(page(Identity, Identity))];
    let data = encode_pages(pages, &uncompressed(), &Unstoppable).unwrap();
    for (index, orientation) in [(0, Rotate90), (1, Identity)] {
        let image = zentiff::decode_region(
            SliceReadAt::new(&data),
            index,
            geometry.region,
            &native(),
            &Unstoppable,
        )
        .unwrap();
        assert_eq!(image.interpretation().orientation, Some(orientation));
        image
            .with_pixels(|view| {
                assert_eq!(view.orientation(), orientation);
                assert_eq!(view.row(0), [12, 34, 56, 255, 78, 90, 123, 255]);
            })
            .unwrap();
    }
    assert!(encode_pages([Ok(page(Rotate90, FlipH))], &uncompressed(), &Unstoppable).is_err());

    // A page's packed width must not leak into the next directory.
    let layout = SampleLayout::new(SampleType::U16, ChannelOrder::Gray)
        .try_with_packing(BitPacking::lsb(12).unwrap())
        .unwrap();
    let format = PixelFormat::new(layout, ColorSpace::GRAY_SRGB).unwrap();
    let samples = [0x123u16, 4095];
    let pixels = PixelBuf::from_bytes(bytemuck::cast_slice(&samples).to_vec(), 2, 1, format)
        .unwrap()
        .with_orientation(Rotate90);
    let first = ImageOutput::packed(
        pixels,
        Vec::new(),
        ImageInterpretation::packed(geometry, Rotate90),
    )
    .unwrap();
    let data = encode_pages(
        [Ok(first), Ok(page(Identity, Identity))],
        &uncompressed(),
        &Unstoppable,
    )
    .unwrap();
    let first = decode(&data, &native(), &Unstoppable).unwrap();
    assert_eq!(first.pixels.format().layout(), layout);
    assert_eq!(
        first.pixels.as_view().row(0),
        bytemuck::cast_slice::<_, u8>(&samples)
    );
    assert_eq!(first.info.orientation, Some(6));
    let second = zentiff::decode_region(
        SliceReadAt::new(&data),
        1,
        geometry.region,
        &native(),
        &Unstoppable,
    )
    .unwrap();
    second
        .with_pixels(|view| {
            assert_eq!(view.format().layout(), SampleLayout::RGBA8);
            assert_eq!(view.orientation(), Identity);
            assert_eq!(view.row(0), [12, 34, 56, 255, 78, 90, 123, 255]);
        })
        .unwrap();
}

#[test]
fn narrow_range_must_not_be_relabeled_full() {
    for spec in [
        PixelFormat::GRAY8_SRGB,
        PixelFormat::RGB8_SRGB,
        PixelFormat::GRAY16_SRGB,
        PixelFormat::RGB16_SRGB,
    ] {
        let format = spec.with_range(zenpixels::SignalRange::Narrow).unwrap();
        let mut codes = Vec::new();
        for level in [16u8, 235] {
            for _ in 0..format.layout().channels() {
                if format.layout().sample() == SampleType::U8 {
                    codes.push(level);
                } else {
                    codes.extend((u16::from(level) << 8).to_ne_bytes());
                }
            }
        }
        let pixels = PixelBuf::from_bytes(codes, 2, 1, format).unwrap();
        let result = encode(&pixels.as_view(), &uncompressed(), &Unstoppable);
        assert!(matches!(
            result.unwrap_err().error(),
            TiffError::UnsupportedFeature(_)
        ));
        #[cfg(feature = "zencodec")]
        {
            use zencodec::encode::{EncodeJob, Encoder, EncoderConfig};
            let codec = zentiff::codec::TiffEncoderCodecConfig::from_config(uncompressed());
            assert!(
                codec
                    .job()
                    .encoder()
                    .unwrap()
                    .encode(pixels.as_view())
                    .is_err()
            );
        }
    }
}

#[cfg(feature = "zencodec")]
#[test]
fn encoder_bounds_memory_and_exact_output_extent() {
    use zencodec::errors::{LimitKind, ResourceError};
    use zencodec::{CodecErrorExt as _, ErrorCategory};
    use zencodec::{
        ResourceLimits,
        encode::{EncodeJob, Encoder, EncoderConfig},
    };
    let pixels =
        PixelBuf::from_bytes(vec![23; 512 * 512], 512, 512, PixelFormat::GRAY8_SRGB).unwrap();
    for big in [false, true] {
        let config = uncompressed().with_big_tiff(big);
        let codec = zentiff::codec::TiffEncoderCodecConfig::from_config(config.clone());
        let encode_limited = |limits| {
            codec
                .clone()
                .job()
                .with_limits(limits)
                .encoder()
                .unwrap()
                .encode(pixels.as_view())
        };
        let file = encode(&pixels.as_view(), &config, &Unstoppable).unwrap();
        let limit = file.len() as u64;
        assert_eq!(
            encode_limited(ResourceLimits::none().with_max_output(limit))
                .unwrap()
                .data(),
            file
        );
        for (limits, kind) in [
            (
                ResourceLimits::none().with_max_output(limit - 1),
                LimitKind::OutputSize,
            ),
            (
                ResourceLimits::none().with_max_output(0),
                LimitKind::OutputSize,
            ),
            (
                ResourceLimits::none().with_max_memory(512 * 512 + 1),
                LimitKind::Memory,
            ),
            (
                ResourceLimits::none().with_max_memory(800_000),
                LimitKind::Memory,
            ),
        ] {
            assert_eq!(
                encode_limited(limits).unwrap_err().error_category(),
                Some(ErrorCategory::Resource(ResourceError::Limits(kind)))
            );
        }
    }
}

#[test]
fn large_strip_work_is_interruptible() {
    use enough::{Stop, StopReason};
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct ThirdPoll(AtomicUsize);
    impl Stop for ThirdPoll {
        fn check(&self) -> Result<(), StopReason> {
            if self.0.fetch_add(1, Ordering::Relaxed) == 2 {
                Err(StopReason::TimedOut)
            } else {
                Ok(())
            }
        }
    }
    let pixels =
        PixelBuf::from_bytes(vec![1; 2048 * 1024], 2048, 1024, PixelFormat::GRAY8_SRGB).unwrap();
    let data = encode(&pixels.as_view(), &uncompressed(), &Unstoppable).unwrap();
    let stop = || ThirdPoll(AtomicUsize::new(0));
    let stopped = |e: &TiffError| matches!(e, TiffError::Stopped(StopReason::TimedOut));
    assert!(encode(&pixels.as_view(), &uncompressed(), &stop()).is_err_and(|e| stopped(e.error())));
    assert!(decode(&data, &native(), &stop()).is_err_and(|e| stopped(e.error())));
}

#[test]
fn cropped_packed_strips_keep_codes_and_canonicalize_opaque_alpha() {
    let layout = SampleLayout::new(SampleType::U16, ChannelOrder::Rgba)
        .try_with_packing(BitPacking::lsb(12).unwrap())
        .unwrap();
    let format = PixelFormat::new(layout, ColorSpace::SRGB.with_alpha(AlphaMode::Opaque)).unwrap();
    let mut raw = Vec::new();
    for i in 0..259 * 177 {
        for v in [i as u16 & 4095, 0x0abc, 0x123, 0] {
            raw.extend(v.to_ne_bytes());
        }
    }
    let pixels = PixelBuf::from_bytes(raw, 259, 177, format).unwrap();
    let view = pixels
        .crop_view(zenpixels::PixelRect {
            x: 1,
            y: 0,
            width: 257,
            height: 177,
        })
        .unwrap();
    for compression in [
        Compression::Uncompressed,
        Compression::PackBits,
        Compression::Lzw,
    ] {
        if compression == Compression::Lzw && !cfg!(feature = "lzw") {
            continue;
        }
        let data = encode(
            &view,
            &uncompressed().with_compression(compression),
            &Unstoppable,
        )
        .unwrap();
        let mut decoder = crate::tiff::decoder::Decoder::open(Cursor::new(&data)).unwrap();
        decoder.next_image().unwrap();
        assert!(decoder.strip_count().unwrap() > 1);
        let out = decode(&data, &native(), &Unstoppable).unwrap();
        assert_eq!(out.pixels.format().layout(), layout);
        assert_eq!(out.pixels.format().alpha(), AlphaMode::Straight);
        for (y, row) in out.pixels.as_view().rows().enumerate() {
            for (x, pixel) in row.as_chunks::<8>().0.iter().enumerate() {
                let expected = [((259 * y + x + 1) as u16) & 4095, 0xabc, 0x123, 4095];
                assert_eq!(pixel, bytemuck::cast_slice::<_, u8>(&expected));
            }
        }
    }
}

#[test]
fn native_packed_samples_roundtrip_at_declared_depth() {
    use crate::tiff::{decoder::Decoder, tags::Tag};
    for bits in (1u8..32).filter(|b| !matches!(b, 8 | 16)) {
        let sample = match bits {
            1..=7 => SampleType::U8,
            9..=15 => SampleType::U16,
            _ => SampleType::U32,
        };
        for (order, color) in [
            (ChannelOrder::Gray, ColorSpace::GRAY_SRGB),
            (
                ChannelOrder::GrayAlpha,
                ColorSpace::GRAY_SRGB.with_alpha(AlphaMode::Straight),
            ),
            (
                ChannelOrder::Rgba,
                ColorSpace::SRGB.with_alpha(AlphaMode::Straight),
            ),
            (ChannelOrder::Rgb, ColorSpace::SRGB),
            (
                ChannelOrder::Cmyk,
                ColorSpace::cmyk(false, AlphaMode::None, None),
            ),
            (
                ChannelOrder::Cmyka,
                ColorSpace::cmyk(false, AlphaMode::Premultiplied, None),
            ),
        ] {
            let layout = SampleLayout::new(sample, order)
                .try_with_packing(BitPacking::lsb(bits).unwrap())
                .unwrap();
            let format = PixelFormat::new(layout, color).unwrap();
            let mut raw = Vec::new();
            let mut expected = Vec::new();
            let mask = (1u32 << bits) - 1;
            for y in 0..3 {
                let mut row = vec![0; (5 * order.channels() * bits as usize).div_ceil(8)];
                for i in 0..5 * order.channels() {
                    let code = [mask, 1, mask - 1, 0, 0x1234_5678 & mask][(i + y) % 5];
                    match sample {
                        SampleType::U8 => raw.push(code as u8),
                        SampleType::U16 => raw.extend((code as u16).to_ne_bytes()),
                        _ => raw.extend(code.to_ne_bytes()),
                    }
                    if bits == 24 && cfg!(target_endian = "little") {
                        row[3 * i..3 * i + 3].copy_from_slice(&code.to_le_bytes()[..3]);
                    } else {
                        for j in 0..bits {
                            let k = i * bits as usize + usize::from(j);
                            row[k / 8] |= (((code >> (bits - 1 - j)) & 1) as u8) << (7 - k % 8);
                        }
                    }
                }
                expected.extend(row);
            }
            let pixels = PixelBuf::from_bytes(raw.clone(), 5, 3, format).unwrap();
            let mut methods = vec![Compression::Uncompressed, Compression::PackBits];
            if cfg!(feature = "lzw") {
                methods.push(Compression::Lzw);
            }
            if cfg!(feature = "deflate") {
                methods.push(Compression::Deflate);
            }
            for compression in methods {
                let config = TiffEncodeConfig::new()
                    .with_compression(compression)
                    .with_big_tiff(compression == Compression::Lzw);
                let data = encode(&pixels.as_view(), &config, &Unstoppable).unwrap();
                if compression == Compression::Uncompressed {
                    let mut decoder = Decoder::open(Cursor::new(&data)).unwrap();
                    decoder.next_image().unwrap();
                    let mut ifd = decoder.current_ifd();
                    let start = ifd.get_tag_unsigned::<u32>(Tag::StripOffsets).unwrap() as usize;
                    let len = ifd.get_tag_unsigned::<u32>(Tag::StripByteCounts).unwrap() as usize;
                    assert_eq!(&data[start..start + len], expected, "{bits} {order:?}");
                }
                let out = decode(&data, &native(), &Unstoppable)
                    .unwrap_or_else(|err| panic!("{bits} {order:?} {compression:?}: {err}"));
                assert_eq!(out.pixels.format().layout(), layout);
                assert_eq!(out.pixels.format().alpha(), pixels.format().alpha());
                assert_eq!(
                    out.pixels.as_view().as_contiguous_bytes().unwrap(),
                    raw,
                    "{bits} {order:?} {compression:?}"
                );
                if let Some(dir) = std::env::var_os("ZENTIFF_PACKED_ORACLE_DIR") {
                    let path = std::path::Path::new(&dir)
                        .join(format!("{order:?}-{bits}-{compression:?}"));
                    std::fs::write(path.with_extension("tif"), &data).unwrap();
                    std::fs::write(path.with_extension("raw"), &raw).unwrap();
                }
                #[cfg(feature = "zencodec")]
                {
                    use zencodec::encode::{EncodeJob, Encoder, EncoderConfig};
                    let codec = zentiff::codec::TiffEncoderCodecConfig::from_config(config);
                    let file = codec
                        .job()
                        .encoder()
                        .unwrap()
                        .encode(pixels.as_view())
                        .unwrap();
                    let out = decode(file.data(), &native(), &Unstoppable).unwrap();
                    assert_eq!(out.pixels.format().layout(), layout);
                    assert_eq!(out.pixels.as_view().as_contiguous_bytes().unwrap(), raw);
                }
            }
        }
    }
}
