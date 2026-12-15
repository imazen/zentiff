//! TIFF decoding and encoding with zenpixels integration.
//!
//! Includes the image-tiff backend and provides a pixel-buffer-oriented API that
//! integrates with the zen* codec ecosystem.
//!
//! # Quick start
//!
//! ```no_run
//! use zentiff::{decode, probe, encode, TiffDecodeConfig, TiffEncodeConfig};
//! use enough::Unstoppable;
//!
//! // Decode
//! let data: &[u8] = &[]; // your TIFF bytes
//! let output = decode(data, &TiffDecodeConfig::default(), &Unstoppable)?;
//! println!("{}x{}", output.info.width, output.info.height);
//!
//! // Encode
//! let encoded = encode(&output.pixels.as_view(), &TiffEncodeConfig::default(), &Unstoppable)?;
//! # Ok::<(), whereat::At<zentiff::TiffError>>(())
//! ```
//!
//! # Supported formats
//!
//! ## Decode
//!
//! All color types and sample depths supported by the decoder:
//! - Gray, GrayAlpha, RGB, RGBA in u8/u16/u32/u64/i8/i16/i32/i64/f16/f32/f64
//! - Palette (expanded to RGB8)
//! - CMYK/CMYKA (converted to RGBA)
//! - YCbCr (converted to RGB with YCbCrCoefficients and ReferenceBlackWhite; JPEG pages with
//!   the `zenjpeg` feature decode through zenjpeg, byte-identical to libtiff + libjpeg-turbo)
//! - Associated alpha is labelled premultiplied
//! - Lab is not supported (no conversion to RGB)
//!
//! ## Encode
//!
//! - Gray, RGB, RGBA in u8/u16/f32
//! - GrayAlpha (expanded to RGBA for encoding)
//! - LZW, Deflate, PackBits, or uncompressed
//! - Horizontal prediction for improved compression
//! - Standard and BigTIFF formats

#![forbid(unsafe_code)]

// Rustdoc compiles this crate before running the public example above.
// Backend doctests belong to the original standalone crates.
#[cfg(not(doctest))]
include!("modules.rs");
