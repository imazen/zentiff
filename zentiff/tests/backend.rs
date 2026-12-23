//! Wrapper tests that build fixtures with the same private backend.

include!("../src/backends.rs");

mod codec_stop;
#[path = "corpus_decode.rs"]
mod corpus_decode;
#[path = "extra_samples.rs"]
mod extra_samples;
#[path = "inventory.rs"]
mod inventory;
#[path = "metadata.rs"]
mod metadata;
#[path = "native.rs"]
mod native;
#[path = "operating_points.rs"]
mod operating_points;
#[path = "orientation.rs"]
mod orientation;
#[path = "pulse.rs"]
mod pulse;
#[path = "zencodec_integration.rs"]
mod zencodec_integration;

#[test]
fn bigtiff_skips_an_unknown_field_type_and_keeps_following_entries() {
    use std::io::Cursor;
    use tiff::decoder::Decoder;
    use tiff::encoder::{TiffEncoder, colortype};
    use tiff::tags::Tag;

    let mut file = Vec::new();
    let mut encoder = TiffEncoder::new_big(Cursor::new(&mut file)).unwrap();
    for pixels in [[0x4a, 0xb6], [0x27, 0xe4]] {
        let mut image = encoder.new_image::<colortype::Gray8>(2, 1).unwrap();
        image
            .encoder()
            .write_tag(Tag::NewSubfileType, 0u32)
            .unwrap();
        image.write_data(&pixels).unwrap();
    }
    let first_ifd = u64::from_ne_bytes(file[8..16].try_into().unwrap()) as usize;
    let entry = first_ifd + 8;
    assert_eq!(&file[entry..entry + 2], &254u16.to_ne_bytes());
    file[entry + 2..entry + 4].copy_from_slice(&99u16.to_ne_bytes());

    let mut decoder = Decoder::open(Cursor::new(file)).unwrap();
    for expected in [[0x4a, 0xb6], [0x27, 0xe4]] {
        decoder.next_image().unwrap();
        assert_eq!(decoder.dimensions().unwrap(), (2, 1));
        let mut samples = [0; 2];
        decoder.read_image_bytes(&mut samples).unwrap();
        assert_eq!(samples, expected);
    }
    assert!(!decoder.more_images());
}
