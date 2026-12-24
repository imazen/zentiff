//! A one-shot stop inside a codec must survive every intervening I/O layer.
use enough::{Stop, StopReason, Unstoppable};
use std::sync::atomic::{AtomicUsize, Ordering};
use zenpixels::{PixelBuf, PixelFormat};
use zentiff::{Compression, TiffDecodeConfig, TiffEncodeConfig, TiffError};

// Stop at a specific codec, independently of the number of TIFF-level checks.
struct Inside {
    site: &'static str,
    hits: AtomicUsize,
    at: usize,
    reason: StopReason,
}

impl Stop for Inside {
    #[track_caller]
    fn check(&self) -> Result<(), StopReason> {
        let path = std::panic::Location::caller().file();
        if path.contains(self.site) && self.hits.fetch_add(1, Ordering::Relaxed) == self.at {
            return Err(self.reason);
        }
        Ok(())
    }
}

fn interrupt(site: &'static str, at: usize, run: impl Fn(&dyn Stop) -> zentiff::Result<()>) {
    for reason in [StopReason::Cancelled, StopReason::TimedOut] {
        let stop = Inside {
            site,
            at,
            hits: AtomicUsize::new(0),
            reason,
        };
        let result = run(&stop);
        assert!(
            matches!(result.as_ref().map_err(|e| e.error()), Err(TiffError::Stopped(r)) if *r == reason),
            "{site} {reason:?}, {} checks: {result:?}",
            stop.hits.load(Ordering::Relaxed)
        );
    }
}

#[cfg(feature = "zencodec")]
fn interrupt_adapter(
    site: &'static str,
    at: usize,
    data: &[u8],
    encode: Option<(&TiffEncodeConfig, &PixelBuf)>,
) {
    use std::borrow::Cow;
    use zencodec::decode::{Decode as _, DecodeJob as _, DecoderConfig as _};
    use zencodec::encode::{EncodeJob as _, Encoder as _, EncoderConfig as _};
    use zencodec::how_far::{SharedPulse, StopOnly};
    use zencodec::{ErrorCategory, errors::CategorizedError as _};
    use zentiff::codec::{TiffDecoderCodecConfig, TiffEncoderCodecConfig};

    for reason in [StopReason::Cancelled, StopReason::TimedOut] {
        let pulse = SharedPulse::new(StopOnly::new(Inside {
            site,
            at,
            hits: AtomicUsize::new(0),
            reason,
        }));
        let result = if let Some((config, pixels)) = encode {
            TiffEncoderCodecConfig::from_config(config.clone())
                .job()
                .with_pulse(pulse)
                .encoder()
                .and_then(|encoder| encoder.encode(pixels.as_view()))
                .map(drop)
        } else {
            TiffDecoderCodecConfig::new()
                .job()
                .with_pulse(pulse)
                .decoder(Cow::Borrowed(data), &[])
                .and_then(|decoder| decoder.decode())
                .map(drop)
        };
        assert_eq!(
            result.map_err(|e| e.category()),
            Err(ErrorCategory::Stopped(reason)),
            "{site}"
        );
    }
}

#[test]
fn interrupt_strip_codecs() {
    let mut seed = 1u32;
    let bytes = (0..131072)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        })
        .collect();
    let pixels = PixelBuf::from_bytes(bytes, 131072, 1, PixelFormat::GRAY8_SRGB).unwrap();
    let check = |method, encoder, decoder| {
        let config = TiffEncodeConfig::new().with_compression(method);
        let file = zentiff::encode(&pixels.as_view(), &config, &Unstoppable).unwrap();
        let out = zentiff::decode(&file, &TiffDecodeConfig::default(), &Unstoppable).unwrap();
        assert_eq!(out.pixels.as_view().row(0), pixels.as_view().row(0));
        #[cfg(feature = "zencodec")]
        {
            interrupt_adapter(encoder, 1, &file, Some((&config, &pixels)));
            interrupt_adapter(decoder, 1, &file, None);
        }
        interrupt(encoder, 1, |stop| {
            zentiff::encode(&pixels.as_view(), &config, stop).map(drop)
        });
        interrupt(decoder, 1, |stop| {
            zentiff::decode(&file, &TiffDecodeConfig::default(), stop).map(drop)
        });
    };
    check(Compression::PackBits, "packbits.rs", "stream.rs");
    #[cfg(feature = "lzw")]
    check(Compression::Lzw, "lzw.rs", "stream.rs");
    #[cfg(feature = "deflate")]
    check(Compression::Deflate, "zenflate", "zenflate");
}

#[cfg(any(
    feature = "webp",
    feature = "zstd",
    feature = "zstd-safe-rust",
    feature = "fax",
    feature = "jpeg-legacy"
))]
#[test]
fn interrupt_corpus_codecs() {
    let root = codec_corpus::Corpus::new()
        .unwrap()
        .get("tiff-conformance")
        .unwrap();
    let check = |file: &str, site, at| {
        let data = std::fs::read(root.join(file)).unwrap();
        let decode =
            |stop: &dyn Stop| zentiff::decode(&data, &TiffDecodeConfig::default(), stop).map(drop);
        decode(&Unstoppable).unwrap();
        interrupt(site, at, decode);
        #[cfg(feature = "zencodec")]
        interrupt_adapter(site, at, &data, None);
    };
    #[cfg(feature = "jpeg-legacy")]
    check(
        "valid/ojpeg_single_strip_no_rowsperstrip.tiff",
        "zenjpeg",
        1,
    );
    #[cfg(feature = "webp")]
    check("edge-cases/usda_naip_256_webp_z3.tif", "zenwebp", 0);
    #[cfg(feature = "zstd")]
    check("valid/int16_zstd.tif", "zenzstd", 0);
    #[cfg(all(feature = "zstd-safe-rust", not(feature = "zstd")))]
    check("valid/int16_zstd.tif", "zstd.rs", 1);
    #[cfg(feature = "fax")]
    {
        check("valid/fax4.tiff", "input.rs", 0);
        // Reach a refill after construction of the unified fax decoder.
        check("valid/fax4.tiff", "input.rs", 1);
    }
}

fn strip(compression: u16, bits: u16, width: u32, payload: &[u8]) -> Vec<u8> {
    use crate::tiff::{encoder::TiffEncoder, tags::Tag};
    use std::io::Cursor;
    let mut data = Vec::new();
    {
        let mut encoder = TiffEncoder::new(Cursor::new(&mut data)).unwrap();
        let mut ifd = encoder.image_directory().unwrap();
        let offset = ifd.write_data(payload).unwrap();
        ifd.write_tag(Tag::ImageWidth, width).unwrap();
        ifd.write_tag(Tag::ImageLength, 1u32).unwrap();
        ifd.write_tag(Tag::BitsPerSample, bits).unwrap();
        ifd.write_tag(Tag::Compression, compression).unwrap();
        ifd.write_tag(Tag::PhotometricInterpretation, 1u16).unwrap();
        ifd.write_tag(Tag::StripOffsets, offset as u32).unwrap();
        ifd.write_tag(Tag::StripByteCounts, payload.len() as u32)
            .unwrap();
        ifd.finish().unwrap();
    }
    data
}

fn check_strip(compression: u16, bits: u16, width: u32, payload: &[u8], site: &'static str) {
    let data = strip(compression, bits, width, payload);
    let decode =
        |stop: &dyn Stop| zentiff::decode(&data, &TiffDecodeConfig::default(), stop).map(drop);
    decode(&Unstoppable).unwrap();
    interrupt(site, 1, decode);
}

#[test]
fn interrupt_long_runs_and_no_output() {
    // No-op packets consume input but emit no output until the last packet.
    let mut packets = vec![128; 65536];
    packets.extend([0, 11]);
    check_strip(32773, 8, 1, &packets, "stream.rs");
    // NeXT runs of one white pixel, ThunderScan raw pixel codes.
    check_strip(32766, 2, 8192, &[0xc1; 8192], "next.rs");
    check_strip(32809, 4, 8192, &[0xc1; 8192], "stream.rs");
}

#[cfg(feature = "zstd-safe-rust")]
#[test]
fn interrupt_high_expansion_zstd() {
    // Single-segment frame with one RLE block of 65536 zero bytes.
    let frame = [0x28, 0xb5, 0x2f, 0xfd, 0x60, 0, 0xff, 3, 0, 8, 0];
    #[cfg(not(feature = "zstd"))]
    check_strip(50000, 8, 65536, &frame, "zstd.rs");
    check_strip(
        50000,
        8,
        65536,
        &frame,
        if cfg!(feature = "zstd") {
            "zenzstd"
        } else {
            "stream.rs"
        },
    );
}

#[cfg(feature = "lzma")]
#[test]
fn interrupt_high_expansion_xz() {
    // 64 KiB of zeros, XZ preset 0, no integrity check.
    let frame = [
        0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x0, 0x0, 0x0, 0xff, 0x12, 0xd9, 0x41, 0x2, 0x0, 0x21, 0x1,
        0xc, 0x0, 0x0, 0x0, 0x8f, 0x98, 0x41, 0x9c, 0xe0, 0xff, 0xff, 0x0, 0x4c, 0x5d, 0x0, 0x0,
        0x6f, 0xfd, 0xff, 0xff, 0xa3, 0xb7, 0xff, 0x47, 0x3e, 0x48, 0x15, 0x72, 0x39, 0x61, 0x51,
        0xb8, 0x92, 0x28, 0xe6, 0xa3, 0x86, 0x7, 0xf9, 0xee, 0xe4, 0x1e, 0x82, 0xd3, 0x2f, 0xc5,
        0x3a, 0x3c, 0x1, 0x4b, 0xb1, 0x7e, 0xc9, 0x8a, 0x8a, 0x4d, 0x2f, 0xa3, 0xd, 0xd9, 0x7f,
        0xa6, 0xe3, 0x8c, 0x23, 0x11, 0x53, 0xe0, 0x59, 0x18, 0xc5, 0x75, 0x8a, 0xe2, 0x77, 0xf8,
        0xb6, 0x94, 0x7f, 0xc, 0x6a, 0xc0, 0xde, 0x74, 0x49, 0x64, 0x5c, 0x9e, 0x3a, 0xd1, 0x0,
        0x0, 0x0, 0x1, 0x60, 0x80, 0x80, 0x4, 0x0, 0x0, 0xf2, 0x75, 0x17, 0x90, 0xa8, 0x0, 0xa,
        0xfc, 0x2, 0x0, 0x0, 0x0, 0x0, 0x0, 0x59, 0x5a,
    ];
    check_strip(34925, 8, 65536, &frame, "stream.rs");
}

#[cfg(feature = "lerc")]
#[test]
fn interrupt_lerc() {
    let blob = lerc::encode_slice(16384, 1, &[73u8; 16384], lerc::Precision::Lossless).unwrap();
    check_strip(34887, 8, 16384, &blob, "lerc_decode.rs");
}

#[cfg(feature = "deflate")]
#[test]
fn interrupt_pixarlog() {
    let blob = zenflate::zlib_compress(&vec![0; 131072], zenflate::CompressionLevel::libdeflate(1))
        .unwrap();
    check_strip(32909, 8, 65536, &blob, "pixarlog.rs");
    check_strip(32909, 8, 65536, &blob, "zenflate");
}

#[cfg(feature = "fax")]
#[test]
fn interrupt_legacy_fax_refill() {
    // The compatibility reader's code tables use Option for a failed refill.
    use crate::tiff::{TiffError as BackendError, decoder::Decoder};
    let root = codec_corpus::Corpus::new()
        .unwrap()
        .get("tiff-conformance")
        .unwrap();
    let data = std::fs::read(root.join("valid/fax4.tiff")).unwrap();
    for reason in [StopReason::Cancelled, StopReason::TimedOut] {
        let mut decoder = Decoder::open(std::io::Cursor::new(&data)).unwrap();
        decoder.next_image().unwrap();
        let mut image = vec![0; decoder.image_buffer_layout().unwrap().complete_len];
        let stop = Inside {
            site: "stream.rs",
            at: 0,
            hits: AtomicUsize::new(0),
            reason,
        };
        let result = decoder.read_image_bytes_with_stop(&mut image, &stop);
        assert!(
            matches!(result, Err(BackendError::Stopped(r)) if r == reason),
            "{result:?}"
        );
    }
}

#[cfg(any(feature = "zstd", feature = "zstd-safe-rust"))]
#[test]
fn zstd_exact_pixels_and_checksum() {
    let decode = |frame: &[u8]| {
        zentiff::decode(
            &strip(50000, 8, 65536, frame),
            &TiffDecodeConfig::default(),
            &Unstoppable,
        )
    };
    let frame = [0x28, 0xb5, 0x2f, 0xfd, 0x60, 0, 0xff, 3, 0, 8, 73];
    let out = decode(&frame).unwrap();
    assert_eq!(out.pixels.as_view().row(0), &[73; 65536]);
    let mut corrupt = frame.to_vec();
    corrupt[4] |= 4; // declared checksum with an incorrect value
    corrupt.extend_from_slice(&[0; 4]);
    assert!(decode(&corrupt).is_err());
    assert!(decode(&frame[..10]).is_err());
}

#[cfg(all(feature = "zstd-safe-rust", not(feature = "zstd")))]
#[test]
fn streaming_zstd_bounds_window_and_output() {
    let decode = |frame: &[u8]| {
        zentiff::decode(
            &strip(50000, 8, 1, frame),
            &TiffDecodeConfig::default(),
            &Unstoppable,
        )
    };
    // A large window in a frame expanding to just one pixel.
    let mut frame = [0x28, 0xb5, 0x2f, 0xfd, 0, 0xc0, 11, 0, 0, 9];
    assert!(matches!(
        decode(&frame).unwrap_err().error(),
        TiffError::LimitExceeded(_)
    ));
    frame[5] = 0;
    assert_eq!(decode(&frame).unwrap().pixels.as_view().row(0), &[9]);
    frame[6] = 19; // two output bytes for a single-byte strip
    assert!(decode(&frame).is_err());
}
