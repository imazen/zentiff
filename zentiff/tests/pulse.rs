//! The job's pulse governs TIFF decodes and encodes, however it reaches the
//! job: a pulse that cannot report, one that can, and
//! the type-erased job's `set_pulse`.
//! - A stop raised before the operation refuses it, with its reason.
//! - A one-shot stop at any later poll still ends it with its reason: the poll
//!   after image-tiff decodes a page, the polls inside zenjpeg while it decodes
//!   a JPEG page, and the poll after the encoder gathers its pixels.
//! - Every arm polls at the same checkpoints.
//! - Larger pages must provide extra cancellation opportunities while reading
//!   and writing strips. JPEG also checks during the inner decode.
//! - An unstopped pulse leaves the output byte-identical to the native API's.
#![cfg(feature = "zencodec")]

#[cfg(feature = "jpeg")]
use crate::tiff;
use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use enough::{Stop, StopReason, Unstoppable};
use zencodec::decode::{Decode as _, DecodeJob as _, DecoderConfig as _, DynDecoderConfig};
use zencodec::encode::{DynEncoderConfig, EncodeJob as _, Encoder as _, EncoderConfig as _};
use zencodec::errors::CategorizedError as _;
use zencodec::how_far::{
    Child, Execution, PhaseSpec, PlanError, Pulse, Report, SharedPulse, StopOnly, Total,
};
use zencodec::{CodecErrorExt as _, ErrorCategory};
use zenpixels::{PixelBuf, PixelFormat, PixelView};
use zentiff::codec::{TiffDecoderCodecConfig, TiffEncoderCodecConfig};
use zentiff::{TiffDecodeConfig, TiffEncodeConfig};

fn rgb8(w: u32, h: u32) -> PixelBuf {
    let data = (0..w * h * 3).map(|i| (i * 7 % 251) as u8).collect();
    PixelBuf::from_typed(data, w, h, PixelFormat::RGB8_SRGB).unwrap()
}

/// Counts its polls; poll number `at` (from 0) returns `reason` and every
/// other poll passes. `usize::MAX` never stops.
#[derive(Clone)]
struct AtPoll {
    polls: Arc<AtomicUsize>,
    at: usize,
    reason: StopReason,
}

impl AtPoll {
    fn new(at: usize, reason: StopReason) -> Self {
        Self {
            polls: Arc::new(AtomicUsize::new(0)),
            at,
            reason,
        }
    }
    fn polls(&self) -> usize {
        self.polls.load(Ordering::Relaxed)
    }
}

impl Stop for AtPoll {
    fn check(&self) -> Result<(), StopReason> {
        if self.polls.fetch_add(1, Ordering::Relaxed) == self.at {
            Err(self.reason)
        } else {
            Ok(())
        }
    }
}

/// [`AtPoll`] as a pulse that can report.
struct Reporting(AtPoll);

impl Stop for Reporting {
    fn check(&self) -> Result<(), StopReason> {
        self.0.check()
    }
}

impl Report for Reporting {
    fn advance(&self, _completed: u64) {}
    fn may_report(&self) -> bool {
        true
    }
}

impl Pulse for Reporting {
    fn split(&self, _: Execution, _: &[PhaseSpec<'_>]) -> Result<Vec<Child<'_>>, PlanError> {
        Err(PlanError::Unsupported)
    }
    fn set_total(&self, _: Total) -> Result<(), PlanError> {
        Ok(())
    }
}

/// How a test hands its stop to the job.
#[derive(Clone, Copy, Debug)]
enum Arm {
    /// `with_pulse`, with a pulse that cannot report (`StopOnly`).
    Quiet,
    /// `with_pulse`, with a pulse that can report.
    Reporting,
    /// `set_pulse` on the type-erased job.
    Erased,
}

const ARMS: [Arm; 3] = [Arm::Quiet, Arm::Reporting, Arm::Erased];

type Image = (u32, u32, PixelFormat, Vec<u8>);

fn image(px: PixelView<'_>) -> Image {
    let bytes = (0..px.height()).flat_map(|y| px.row(y).to_vec()).collect();
    (px.width(), px.height(), px.format().clone(), bytes)
}

/// Decodes `data` with `stop` installed through `arm`.
fn decode(data: &[u8], arm: Arm, stop: AtPoll) -> Result<Image, ErrorCategory> {
    let config = TiffDecoderCodecConfig::new();
    if let Arm::Erased = arm {
        let dynamic: &dyn DynDecoderConfig = &config;
        let mut job = dynamic.dyn_job();
        job.set_pulse(SharedPulse::new(StopOnly::new(stop)));
        return job
            .into_decoder(Cow::Borrowed(data), &[])
            .and_then(|d| d.decode())
            .map(|o| image(o.pixels()))
            .map_err(|e| e.error_category().expect("a categorized error"));
    }
    let job = config.job();
    let job = match arm {
        Arm::Quiet => job.with_pulse(SharedPulse::new(StopOnly::new(stop))),
        Arm::Reporting => job.with_pulse(SharedPulse::new(Reporting(stop))),
        Arm::Erased => unreachable!(),
    };
    job.decoder(Cow::Borrowed(data), &[])
        .and_then(|d| d.decode())
        .map(|o| image(o.pixels()))
        .map_err(|e| e.category())
}

/// Encodes `pixels` with `stop` installed through `arm`.
fn encode(pixels: PixelView<'_>, arm: Arm, stop: AtPoll) -> Result<Vec<u8>, ErrorCategory> {
    let config = TiffEncoderCodecConfig::new();
    if let Arm::Erased = arm {
        let dynamic: &dyn DynEncoderConfig = &config;
        let mut job = dynamic.dyn_job();
        job.set_pulse(SharedPulse::new(StopOnly::new(stop)));
        return job
            .into_encoder()
            .and_then(|e| e.encode(pixels))
            .map(|o| o.into_vec())
            .map_err(|e| e.error_category().expect("a categorized error"));
    }
    let job = config.job();
    let job = match arm {
        Arm::Quiet => job.with_pulse(SharedPulse::new(StopOnly::new(stop))),
        Arm::Reporting => job.with_pulse(SharedPulse::new(Reporting(stop))),
        Arm::Erased => unreachable!(),
    };
    job.encoder()
        .and_then(|e| e.encode(pixels))
        .map(|o| o.into_vec())
        .map_err(|e| e.category())
}

fn native_tiff(pixels: &PixelBuf) -> Vec<u8> {
    zentiff::encode(
        &pixels.as_view(),
        &TiffEncodeConfig::default(),
        &Unstoppable,
    )
    .unwrap()
}

#[test]
fn a_stopped_job_decodes_and_encodes_nothing() {
    let pixels = rgb8(64, 48);
    let tiff = native_tiff(&pixels);
    for arm in ARMS {
        for reason in [StopReason::Cancelled, StopReason::TimedOut] {
            let stopped = Err(ErrorCategory::Stopped(reason));
            assert_eq!(
                decode(&tiff, arm, AtPoll::new(0, reason)).map(|_| ()),
                stopped,
                "decode {arm:?} {reason:?}"
            );
            assert_eq!(
                encode(pixels.as_view(), arm, AtPoll::new(0, reason)).map(|_| ()),
                stopped,
                "encode {arm:?} {reason:?}"
            );
        }
    }
}

#[test]
fn every_poll_keeps_a_one_shot_stop() {
    let pixels = rgb8(64, 48);
    let tiff = native_tiff(&pixels);
    for arm in ARMS {
        let dec = AtPoll::new(usize::MAX, StopReason::TimedOut);
        decode(&tiff, arm, dec.clone()).unwrap();
        let enc = AtPoll::new(usize::MAX, StopReason::TimedOut);
        encode(pixels.as_view(), arm, enc.clone()).unwrap();
        assert!(dec.polls() >= 2 && enc.polls() >= 2);
        for reason in [StopReason::TimedOut, StopReason::Cancelled] {
            let stopped = Err(ErrorCategory::Stopped(reason));
            for at in 0..dec.polls() {
                assert_eq!(
                    decode(&tiff, arm, AtPoll::new(at, reason)).map(|_| ()),
                    stopped,
                    "decode {arm:?} poll {at} of {}",
                    dec.polls()
                );
            }
            for at in 0..enc.polls() {
                assert_eq!(
                    encode(pixels.as_view(), arm, AtPoll::new(at, reason)).map(|_| ()),
                    stopped,
                    "encode {arm:?} poll {at} of {}",
                    enc.polls()
                );
            }
        }
    }
}

#[test]
fn larger_strip_pages_add_checkpoints_in_every_arm() {
    let mut previous = None;
    for arm in ARMS {
        let mut polls = Vec::new();
        for (w, h) in [(64, 48), (512, 384)] {
            let pixels = rgb8(w, h);
            let tiff = native_tiff(&pixels);
            let decoded = AtPoll::new(usize::MAX, StopReason::TimedOut);
            decode(&tiff, arm, decoded.clone()).unwrap();
            let encoded = AtPoll::new(usize::MAX, StopReason::TimedOut);
            encode(pixels.as_view(), arm, encoded.clone()).unwrap();
            polls.push((decoded.polls(), encoded.polls()));
        }
        assert!(polls[0].0 >= 2 && polls[0].1 >= 2);
        assert!(
            polls[1].0 > polls[0].0 && polls[1].1 > polls[0].1,
            "{arm:?} {polls:?}"
        );
        if let Some(other) = previous {
            assert_eq!(polls, other);
        }
        previous = Some(polls);
    }
}

#[test]
fn probe_and_output_info_obey_job_limits_and_cancellation() {
    use zencodec::{
        ResourceLimits,
        errors::{LimitKind, ResourceError},
    };
    let data = native_tiff(&rgb8(64, 48));
    let job = TiffDecoderCodecConfig::new()
        .job()
        .with_limits(ResourceLimits::none().with_max_input_bytes(data.len() as u64 - 1));
    let limit = ErrorCategory::Resource(ResourceError::Limits(LimitKind::InputSize));
    assert_eq!(job.probe(&data).unwrap_err().category(), limit);
    assert_eq!(job.output_info(&data).unwrap_err().category(), limit);
    for reason in [StopReason::Cancelled, StopReason::TimedOut] {
        for at in [0, 1] {
            let job = || {
                TiffDecoderCodecConfig::new()
                    .job()
                    .with_pulse(SharedPulse::new(StopOnly::new(AtPoll::new(at, reason))))
            };
            assert_eq!(
                job().probe(&data).unwrap_err().category(),
                ErrorCategory::Stopped(reason)
            );
            assert_eq!(
                job().output_info(&data).unwrap_err().category(),
                ErrorCategory::Stopped(reason)
            );
        }
    }
}

#[test]
fn orientation_checks_preserve_stop_reasons() {
    let pixels = rgb8(257, 129).with_orientation(zenpixels::Orientation::Rotate90);
    let data = native_tiff(&pixels);
    let bake = |stop| {
        TiffDecoderCodecConfig::new()
            .job()
            .with_orientation(zencodec::OrientationHint::Correct)
            .with_pulse(SharedPulse::new(StopOnly::new(stop)))
            .decoder(Cow::Borrowed(&data), &[])
            .and_then(|decoder| decoder.decode())
            .map_err(|e| e.category())
    };
    let before = AtPoll::new(usize::MAX, StopReason::TimedOut);
    decode(&data, Arm::Quiet, before.clone()).unwrap();
    let total = AtPoll::new(usize::MAX, StopReason::TimedOut);
    let result = bake(total.clone()).unwrap();
    assert_eq!((result.width(), result.height()), (129, 257));
    // Require checks inside the transform in addition to the final check.
    assert!(total.polls() > before.polls() + 1);
    for at in before.polls()..total.polls() {
        for reason in [StopReason::TimedOut, StopReason::Cancelled] {
            assert_eq!(
                bake(AtPoll::new(at, reason)).map(|_| ()),
                Err(ErrorCategory::Stopped(reason))
            );
        }
    }
}

#[test]
fn an_unstopped_pulse_changes_nothing() {
    let pixels = rgb8(64, 48);
    let tiff = native_tiff(&pixels);
    let native = zentiff::decode(&tiff, &TiffDecodeConfig::default(), &Unstoppable).unwrap();
    let expected = image(native.pixels.as_view());
    assert!(matches!(
        expected.2.color(),
        zenpixels::ColorSpace::Rgb {
            transfer: zenpixels::Transfer::Unknown,
            ..
        }
    ));
    // TIFF carries no transfer function, so the decode labels it unknown;
    // the samples come back exactly.
    let (w, h, _, bytes) = image(pixels.as_view());
    assert_eq!(
        (expected.0, expected.1, expected.2.layout(), &expected.3),
        (w, h, PixelFormat::RGB8_SRGB.layout(), &bytes),
        "lossless round trip"
    );
    for arm in ARMS {
        let stop = AtPoll::new(usize::MAX, StopReason::TimedOut);
        assert_eq!(
            decode(&tiff, arm, stop).as_ref(),
            Ok(&expected),
            "decode {arm:?}"
        );
        let stop = AtPoll::new(usize::MAX, StopReason::TimedOut);
        assert_eq!(
            encode(pixels.as_view(), arm, stop).as_ref(),
            Ok(&tiff),
            "encode {arm:?}"
        );
    }
}

/// zenjpeg polls the pulse while it decodes a JPEG page; its stop keeps its
/// reason through zentiff, and the unstopped page still matches libtiff.
#[cfg(feature = "jpeg")]
mod jpeg_pages {
    use super::*;

    /// FNV-1a 64 of the RGB8 image libtiff 4.7.2 with libjpeg-turbo decodes
    /// from each file (`tests/jpeg_libjpeg_turbo.rs`).
    const FILES: [(&str, (u32, u32), u64); 2] = [
        ("quad-jpeg.tif", (512, 384), 0xd222_aa79_3f4e_48b9),
        ("tiled-jpeg-ycbcr.tif", (374, 499), 0xed32_2167_3429_14c6),
    ];

    fn fnv1a64(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
        })
    }

    fn file(name: &str) -> Vec<u8> {
        let corpus = codec_corpus::Corpus::new().expect("codec-corpus is required for this test");
        let dir = corpus
            .get("tiff-conformance")
            .expect("tiff-conformance corpus is required for this test")
            .join("valid");
        std::fs::read(dir.join(name)).unwrap()
    }

    /// The page's JPEG chunks (strips or tiles), read with image-tiff.
    fn chunks(data: &[u8]) -> usize {
        let mut tiff = tiff::decoder::Decoder::open(std::io::Cursor::new(data)).unwrap();
        tiff.next_image().unwrap();
        let n = match tiff.get_chunk_type() {
            tiff::decoder::ChunkType::Strip => tiff.strip_count(),
            tiff::decoder::ChunkType::Tile => tiff.tile_count(),
        };
        n.unwrap() as usize
    }

    /// The polls an unstopped decode of `data` makes through `arm`, after
    /// checking the page against libtiff's hash.
    fn polls(data: &[u8], arm: Arm, (w, h): (u32, u32), libtiff: u64) -> usize {
        let unstopped = AtPoll::new(usize::MAX, StopReason::TimedOut);
        let (dw, dh, _, rgb) = decode(data, arm, unstopped.clone()).expect("an unstopped decode");
        assert_eq!((dw, dh, fnv1a64(&rgb)), (w, h, libtiff), "{arm:?}");
        unstopped.polls()
    }

    /// zentiff polls between native calls: when the decode starts, before each
    /// JPEG chunk and once the page is decoded. Every other poll is zenjpeg's,
    /// inside a chunk's decode.
    #[test]
    fn zenjpeg_polls_inside_each_jpeg_chunk() {
        for (name, size, libtiff) in FILES {
            let data = file(name);
            let between = 2 + chunks(&data);
            for arm in ARMS {
                let total = polls(&data, arm, size, libtiff);
                println!(
                    "{name} {arm:?}: {total} polls, {between} between native calls, {} inside zenjpeg",
                    total.saturating_sub(between)
                );
                assert!(
                    total > between,
                    "{name} {arm:?}: {total} polls, {between} between"
                );
            }
        }
    }

    #[test]
    fn a_jpeg_page_keeps_the_reason_at_every_poll() {
        for (name, size, libtiff) in FILES {
            let data = file(name);
            let counts: Vec<usize> = ARMS
                .iter()
                .map(|&arm| polls(&data, arm, size, libtiff))
                .collect();
            assert!(
                counts.iter().all(|&n| n == counts[0]),
                "{name} polls per arm: {counts:?}"
            );
            for arm in ARMS {
                for at in 0..counts[0] {
                    assert_eq!(
                        decode(&data, arm, AtPoll::new(at, StopReason::TimedOut)).map(|_| ()),
                        Err(ErrorCategory::Stopped(StopReason::TimedOut)),
                        "{name} {arm:?} poll {at} of {}",
                        counts[0]
                    );
                }
            }
        }
    }
}
