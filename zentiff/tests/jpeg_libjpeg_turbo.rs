//! JPEG pages decoded through zenjpeg match libtiff + libjpeg-turbo byte for byte.
//!
//! The hashes are FNV-1a 64 of the RGB8 image that libtiff 4.7.2 with libjpeg-turbo (through
//! Pillow 13.0.0's `Image.convert("RGB")`) decodes from each tiff-conformance file, recorded
//! 2026-10-25. The same comparison over 64 generated JPEG TIFFs (4:4:4, 4:2:2, 4:2:0; q30/75/95;
//! strips and tiles; odd sizes; gray; RGB photometric) found every one byte-identical.
#![cfg(any(feature = "jpeg", feature = "jpeg-legacy"))]

use enough::Unstoppable;
use zentiff::{TiffDecodeConfig, decode};

fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[test]
#[cfg(feature = "jpeg")]
fn jpeg_pages_match_libjpeg_turbo() {
    let corpus = codec_corpus::Corpus::new().expect("codec-corpus is required for this test");
    let dir = corpus
        .get("tiff-conformance")
        .expect("tiff-conformance corpus is required for this test")
        .join("valid");
    for (name, (width, height), libtiff) in [
        ("quad-jpeg.tif", (512, 384), 0xd222_aa79_3f4e_48b9_u64),
        ("quad-tile.jpg.tiff", (512, 384), 0xa190_7ea9_1916_4497),
        ("tiled-jpeg-ycbcr.tif", (374, 499), 0xed32_2167_3429_14c6),
        ("tiled-jpeg-rgb-u8.tif", (374, 499), 0x7e58_eaf9_bc5b_e283),
    ] {
        let data = std::fs::read(dir.join(name)).unwrap();
        let out = decode(&data, &TiffDecodeConfig::default(), &Unstoppable).unwrap();
        assert_eq!(
            (out.pixels.width(), out.pixels.height()),
            (width, height),
            "{name}"
        );
        let rgb = out.pixels.as_view().as_contiguous_bytes().unwrap();
        assert_eq!(rgb.len(), (width * height * 3) as usize, "{name}");
        assert_eq!(
            fnv1a64(rgb),
            libtiff,
            "{name}: differs from libtiff + libjpeg-turbo"
        );
    }
}

// libtiff exposes the stored components. The reference applies TIFF's WhiteIsZero
// inversion, planar interleave, and CMYK-to-RGBA conversion where needed. The legacy
// hashes preserve the previous decoder's rounding on the same fixtures.
#[test]
fn jpeg_layouts_match_the_selected_decoder() {
    use zentiff::TiffColorType::{CMYK, Gray, RGB, RGBA};

    let cases = [
        (
            "gray-white-is-zero",
            include_bytes!("fixtures/jpeg-layouts/gray-white-is-zero.tif").as_slice(),
            (16, 16, 1, Gray(8)),
            0x08f770207be7db1a,
            0xb530a6b2db2a7028,
        ),
        (
            "cmyk",
            include_bytes!("fixtures/jpeg-layouts/cmyk.tif").as_slice(),
            (16, 16, 4, CMYK(8)),
            0x0ad0b86676feb80d,
            0x3f62f1cc2727eaa6,
        ),
        (
            "planar-rgb",
            include_bytes!("fixtures/jpeg-layouts/planar-rgb.tif").as_slice(),
            (16, 16, 3, RGB(8)),
            0xeed9d78e2ac06f11,
            0x01e44264679a7a69,
        ),
        (
            "rgb-with-extra-sample",
            include_bytes!("fixtures/jpeg-layouts/rgb-with-extra-sample.tif").as_slice(),
            (16, 16, 4, RGBA(8)),
            0x2fee1eaa4ec14d65,
            0x764286c4b3ade207,
        ),
        (
            "changed-color-space-second-tile",
            include_bytes!("fixtures/jpeg-layouts/changed-color-space-second-tile.tif").as_slice(),
            (32, 16, 3, RGB(8)),
            0x45304815a1e5f76c,
            0x1b7a4344eac50e8c,
        ),
    ];
    for (name, data, (width, height, channels, color), libtiff, legacy) in cases {
        let image = decode(data, &TiffDecodeConfig::default(), &Unstoppable).unwrap();
        assert_eq!(
            (image.pixels.width(), image.pixels.height()),
            (width, height),
            "{name}"
        );
        assert_eq!(image.info.color_type, color, "{name}");
        let pixels = image.pixels.as_view().as_contiguous_bytes().unwrap();
        assert_eq!(pixels.len(), (width * height * channels) as usize, "{name}");
        assert_eq!(
            fnv1a64(pixels),
            if cfg!(feature = "jpeg") {
                libtiff
            } else {
                legacy
            },
            "{name}"
        );
    }
}
