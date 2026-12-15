use crate::tiff;
use std::io::Cursor;

use enough::Unstoppable;
use tiff::decoder::Decoder;
use tiff::tags::{Tag, Type};
use zenpixels::{AlphaMode, ColorSpace, PixelBuf, PixelFormat, SampleLayout};
use zentiff::{TiffDecodeConfig, TiffEncodeConfig, decode, encode};

// Use the backend API shared by the fork and crates.io tiff 0.11.3.
#[allow(deprecated)]
fn check_file(data: &[u8], samples: &[u8], channels: u16, extra: u16) {
    let mut tiff = Decoder::new(Cursor::new(data)).unwrap();
    let mut ifd = tiff.image_ifd();
    assert_eq!(
        ifd.get_tag_unsigned::<u16>(Tag::SamplesPerPixel).unwrap(),
        channels
    );
    assert_eq!(
        ifd.get_tag_u16_vec(Tag::BitsPerSample).unwrap(),
        vec![8; usize::from(channels)]
    );
    let entry = ifd
        .find_entry(Tag::ExtraSamples)
        .expect("the alpha sample needs a TIFF tag");
    assert_eq!((entry.field_type(), entry.count()), (Type::SHORT, 1));
    assert_eq!(
        ifd.get_tag_unsigned::<u16>(Tag::ExtraSamples).unwrap(),
        extra
    );
    let decoded = decode(data, &TiffDecodeConfig::default(), &Unstoppable).unwrap();
    assert_eq!(
        decoded.pixels.as_view().as_contiguous_bytes().unwrap(),
        samples
    );
    assert_eq!(
        decoded.pixels.format().color().alpha(),
        if extra == 1 {
            AlphaMode::Premultiplied
        } else {
            AlphaMode::Straight
        }
    );
}

#[test]
fn alpha_layout_and_samples_are_preserved() {
    let cases = [
        (
            SampleLayout::RGBA8,
            AlphaMode::Straight,
            &[63, 120, 240, 85, 253, 7, 199, 255][..],
            &[63, 120, 240, 85, 253, 7, 199, 255][..],
            "rgba-straight",
        ),
        (
            SampleLayout::RGBA8,
            AlphaMode::Premultiplied,
            &[15, 40, 80, 85, 253, 7, 199, 255][..],
            &[45, 120, 240, 85, 253, 7, 199, 255][..],
            "rgba-associated",
        ),
        (
            SampleLayout::RGBA8,
            AlphaMode::Opaque,
            &[63, 120, 240, 255, 253, 7, 199, 255][..],
            &[63, 120, 240, 255, 253, 7, 199, 255][..],
            "rgba-opaque",
        ),
        (
            SampleLayout::GRAYA8,
            AlphaMode::Straight,
            &[60, 85, 71, 255][..],
            &[60, 60, 60, 85, 71, 71, 71, 255][..],
            "graya-straight",
        ),
        (
            SampleLayout::GRAYA8,
            AlphaMode::Premultiplied,
            &[50, 85, 71, 255][..],
            &[150, 150, 150, 85, 71, 71, 71, 255][..],
            "graya-associated",
        ),
    ];
    let oracle = std::env::var_os("ZENTIFF_ALPHA_ORACLE_DIR").map(std::path::PathBuf::from);
    for (layout, mode, samples, rgba, name) in cases {
        let base = if layout.order().is_gray_family() {
            ColorSpace::GRAY_SRGB
        } else {
            ColorSpace::SRGB
        };
        let format = PixelFormat::new(layout, base.with_alpha(mode)).unwrap();
        let pixels = PixelBuf::from_typed(samples.to_vec(), 2, 1, format).unwrap();
        let extra = if mode == AlphaMode::Premultiplied {
            1
        } else {
            2
        };
        let data = encode(
            &pixels.as_view(),
            &TiffEncodeConfig::default(),
            &Unstoppable,
        )
        .unwrap();
        check_file(&data, samples, layout.channels() as u16, extra);
        if let Some(dir) = &oracle {
            std::fs::write(dir.join(format!("{name}.tif")), &data).unwrap();
            std::fs::write(dir.join(format!("{name}.rgba")), rgba).unwrap();
        }

        #[cfg(feature = "zencodec")]
        {
            use zencodec::encode::{EncodeJob, Encoder, EncoderConfig};
            use zencodec::{Metadata, MetadataPolicy};
            let with_meta = zentiff::codec::TiffEncoderCodecConfig::new()
                .job()
                .with_unfiltered_metadata(zenmeta::metadata::filter(
                    &Metadata::none().with_xmp(b"<xmp/>".as_slice()),
                    &MetadataPolicy::PreserveExact,
                ))
                .encoder()
                .unwrap()
                .encode(pixels.as_view())
                .unwrap();
            assert_eq!(
                zentiff::probe(with_meta.data()).unwrap().xmp.as_deref(),
                Some(b"<xmp/>".as_slice())
            );
            check_file(with_meta.data(), samples, layout.channels() as u16, extra);
            if let Some(dir) = &oracle {
                std::fs::write(dir.join(format!("{name}-metadata.tif")), with_meta.data()).unwrap();
                std::fs::write(dir.join(format!("{name}-metadata.rgba")), rgba).unwrap();
            }
        }
    }
}
