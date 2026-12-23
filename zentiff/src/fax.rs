//! Assemble TIFF CCITT strips and tiles with the upstream fax decoder.

#![allow(deprecated)] // Match the published tiff 0.11 decoder API.
use crate::fax_backend::unified::{ByteSource, DecodeOptions, Decoder, Error, Row};
use crate::tiff;
use crate::tiff::{decoder::DecodingResult, tags::Tag};
use alloc::{format, vec::Vec};
use enough::{Stop, StopReason};

mod input;
use std::io::{Read, Seek};
use whereat::at;

use crate::{Result, TiffDecodeConfig, TiffError, TiffInfo, alloc_util::vec_zeroed};

pub(crate) fn decode<R: Read + Seek>(
    tiff: &mut tiff::decoder::Decoder<R>,
    data: &[u8],
    info: &TiffInfo,
    config: &TiffDecodeConfig,
    stop: &dyn Stop,
) -> Result<DecodingResult> {
    let invalid = || {
        at!(TiffError::InvalidInput(
            "invalid CCITT strip or tile".into()
        ))
    };
    if !matches!(info.color_type, crate::TiffColorType::Gray(1)) {
        return Err(at!(TiffError::UnsupportedFeature(
            "CCITT requires bilevel grayscale".into()
        )));
    }

    let tiled = tiff.get_chunk_type() == tiff::decoder::ChunkType::Tile;
    let (width, height) = (info.width, info.height);
    let (chunk_width, chunk_height) = tiff.chunk_dimensions();
    if chunk_width == 0 || chunk_height == 0 || (tiled && !chunk_width.is_multiple_of(8)) {
        return Err(invalid());
    }
    let across = width.div_ceil(chunk_width);
    let down = height.div_ceil(chunk_height);
    let total = across.checked_mul(down).ok_or_else(invalid)? as usize;
    let (offset_tag, lengths_tag) = match tiled {
        true => (Tag::TileOffsets, Tag::TileByteCounts),
        false => (Tag::StripOffsets, Tag::StripByteCounts),
    };
    let offsets = tiff
        .get_tag_u64_vec(offset_tag)
        .map_err(|err| at!(TiffError::from_tiff(err)))?;
    let lengths = tiff
        .get_tag_u64_vec(lengths_tag)
        .map_err(|err| at!(TiffError::from_tiff(err)))?;
    if offsets.len() != total || lengths.len() != total {
        return Err(invalid());
    }

    let tag = |tiff: &mut tiff::decoder::Decoder<R>, tag| {
        tiff.find_tag_unsigned::<u32>(tag)
            .map_err(|err| at!(TiffError::from_tiff(err)))
    };
    let msb = match tag(tiff, Tag::Unknown(266))?.unwrap_or(1) {
        1 => true,
        2 => false,
        _ => return Err(invalid()),
    };
    let black_is_1 = match info.photometric {
        Some(0) => false,
        Some(1) => true,
        _ => return Err(invalid()),
    };
    let group3 = info.compression == Some(3);
    let options = tag(tiff, Tag::Unknown(if group3 { 292 } else { 293 }))?.unwrap_or(0);
    let stride = width.div_ceil(8) as usize;
    let chunk_stride = chunk_width.div_ceil(8) as usize;
    // Padded tiles can be wider than the image. Include fax's three run
    // arrays and the temporary packed row in the native peak estimate.
    let scratch = u64::from(chunk_width) * 24 + chunk_stride as u64;
    if config
        .max_memory_bytes
        .is_some_and(|max| scratch.saturating_add(u64::from(width) * u64::from(height)) > max)
    {
        return Err(at!(TiffError::LimitExceeded(
            "CCITT workspace exceeds memory limit".into()
        )));
    }
    let output_len = stride.checked_mul(height as usize).ok_or_else(invalid)?;
    let mut packed: Vec<u8> = vec_zeroed(config.alloc_pref, true, output_len)?;
    let mut row: Vec<u8> = vec_zeroed(config.alloc_pref, true, chunk_stride)?;
    for (index, (offset, length)) in offsets.into_iter().zip(lengths).enumerate() {
        stop.check()
            .map_err(|reason| at!(TiffError::from(reason)))?;
        let start = usize::try_from(offset).map_err(|_| invalid())?;
        let end = offset
            .checked_add(length)
            .and_then(|end| usize::try_from(end).ok())
            .ok_or_else(invalid)?;
        let strip = data.get(start..end).ok_or_else(invalid)?;
        let x = (index as u32 % across) * chunk_width;
        let y = (index as u32 / across) * chunk_height;
        let active_rows = chunk_height.min(height - y);
        let rows = if tiled { chunk_height } else { active_rows };
        let options = if group3 {
            DecodeOptions::tiff_group3(chunk_width, rows, options)
        } else {
            DecodeOptions::tiff_group4_with_options(chunk_width, rows, options)
        }
        .map_err(fax_error)?
        .with_msb_first(msb)
        .with_black_is_1(black_is_1);
        let active_bytes = chunk_stride.min(stride - x as usize / 8);
        let store = |scan: u32, decoded: Row<'_>| {
            if scan < active_rows {
                decoded.pack(&mut row);
                let start = (y + scan) as usize * stride + x as usize / 8;
                packed[start..start + active_bytes].copy_from_slice(&row[..active_bytes]);
            }
        };
        if stop.may_stop() {
            let decoder = Decoder::new(input::bytes(strip, stop), options).map_err(input_error)?;
            read_rows(decoder, rows, stop, store, input_error)?;
        } else {
            let decoder = Decoder::from_slice(strip, options).map_err(fax_error)?;
            read_rows(decoder, rows, stop, store, fax_error)?;
        }
    }
    Ok(DecodingResult::U8(packed))
}

fn read_rows<R: ByteSource>(
    mut decoder: Decoder<R>,
    rows: u32,
    stop: &dyn Stop,
    mut store: impl FnMut(u32, Row<'_>),
    map_error: impl Fn(Error<R::Error>) -> whereat::At<TiffError>,
) -> Result<()> {
    for scan in 0..rows {
        stop.check()
            .map_err(|reason| at!(TiffError::from(reason)))?;
        let decoded = decoder.next_row().map_err(&map_error)?.ok_or_else(|| {
            at!(TiffError::InvalidInput(
                "invalid CCITT strip or tile".into()
            ))
        })?;
        store(scan, decoded);
    }
    Ok(())
}

fn input_error(error: Error<StopReason>) -> whereat::At<TiffError> {
    match error {
        Error::Reader(reason) => at!(TiffError::Stopped(reason)),
        other => fax_error(other),
    }
}

fn fax_error<E>(error: Error<E>) -> whereat::At<TiffError> {
    match error {
        Error::Unsupported => at!(TiffError::UnsupportedFeature(
            "CCITT uncompressed mode".into()
        )),
        Error::LimitExceeded => at!(TiffError::LimitExceeded("CCITT decoder limit".into())),
        _ => at!(TiffError::Decode(format!("CCITT: {error}"))),
    }
}
