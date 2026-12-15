#![cfg(feature = "fax")]

use enough::Unstoppable;
use zentiff::{TiffDecodeConfig, decode};

fn bytes(hex: &str) -> Vec<u8> {
    hex.split_ascii_whitespace()
        .flat_map(|line| line.as_bytes().as_chunks::<2>().0)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

#[test]
fn fax_strips_and_tiles_match_libtiff_pixels() {
    // Generated with libtiff 4.7.2 tiffcp, with both photometric conventions,
    // both FillOrders, a short last strip, and padding on the bottom/right tiles.
    let fixtures = [
        ("g3-1d", include_str!("fax/g3-1d.hex"), false),
        ("g3-2d-lsb", include_str!("fax/g3-2d-lsb.hex"), true),
        ("g4-lsb", include_str!("fax/g4-lsb.hex"), false),
        (
            "g4-tiled-bigtiff",
            include_str!("fax/g4-tiled-bigtiff.hex"),
            true,
        ),
    ];
    for (name, fixture, minisblack) in fixtures {
        let data = bytes(fixture);
        let output = decode(&data, &TiffDecodeConfig::default(), &Unstoppable)
            .unwrap_or_else(|err| panic!("{name}: {err}"));
        let (width, height) = (output.info.width, output.info.height);
        assert_eq!((width, height), (19, 35), "{name}");
        let view = output.pixels.as_view();
        let mut actual = Vec::new();
        for y in 0..height {
            let expected: Vec<u8> = (0..width)
                .map(|x| 255 * u8::from(((x + 3 * y + y / 5) % 9 < 4) == minisblack))
                .collect();
            assert_eq!(view.row(y), expected, "{name}, row {y}");
            actual.extend_from_slice(view.row(y));
        }
        if let Some(dir) = std::env::var_os("ZENTIFF_COLLECTION_ORACLE_DIR") {
            std::fs::write(
                std::path::Path::new(&dir).join(format!("{name}.zentiff")),
                actual,
            )
            .unwrap();
        }
    }
}
