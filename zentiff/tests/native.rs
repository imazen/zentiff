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
        assert!(
            encode(
                &output.pixels.as_view(),
                &TiffEncodeConfig::new(),
                &Unstoppable
            )
            .is_err()
        );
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
    struct Cancel(AtomicUsize);
    impl Stop for Cancel {
        fn check(&self) -> Result<(), StopReason> {
            match self.0.fetch_add(1, Ordering::Relaxed) {
                2 => Err(StopReason::TimedOut),
                _ => Ok(()),
            }
        }
    }
    let data = fixture(64, 1, 3, 8193, &vec![0; 3 * 8193 * 8]);
    let stop = Cancel(AtomicUsize::new(0));
    let err = decode(&data, &native(), &stop).unwrap_err();
    assert!(matches!(
        err.error(),
        TiffError::Stopped(StopReason::TimedOut)
    ));
    assert_eq!(stop.0.load(Ordering::Relaxed), 3);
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
