//! JPEG pages (Compression 7) through zenjpeg.
//!
//! zenjpeg's default decode (islow IDCT, fancy upsampling, libjpeg-turbo's YCbCr->RGB tables) is
//! byte-for-byte libjpeg-turbo's, so a YCbCr page decodes to the RGB that libtiff produces with
//! `JPEGCOLORMODE_RGB`, and RGB and gray pages decode to their stored samples as libtiff returns
//! them. 12-bit pages decode the same way to samples in their native 0-4095 range (zenjpeg's
//! `OutputTarget::Native16`, sample-equal to libjpeg-turbo 3.2.0), which is what libtiff returns
//! for them, held in u16 as zentiff holds other 9-16-bit samples. TIFF color layouts that
//! carry raw components use zenjpeg's native component reader.

// `DecodingResult` and `Decoder::find_tag` are the crates.io tiff 0.11.3 API, which published
// builds use; the workspace's image-tiff fork deprecates them in favour of names 0.11.3 lacks.
#![allow(deprecated)]

use crate::alloc_util::{AllocPref, vec_zeroed};
use crate::decode::{TiffColorType, TiffInfo};
use crate::error::{Result, TiffError};
use crate::tiff::decoder::{Decoder, DecodingResult};
use crate::tiff::tags::Tag;
use enough::Stop;
use whereat::at;
use zenjpeg::container::{MarkerKind, marker};
use zenjpeg::decoder::{ColorSpace, Output, OutputTarget, PixelFormat, Reconstruction, Rows};

/// Decode a JPEG page with zenjpeg, or `Ok(None)` when this path does not handle it.
///
/// The returned buffer holds TIFF sample planes, with interleaved samples for chunky TIFFs.
pub(crate) fn decode_page<R: std::io::Read + std::io::Seek>(
    decoder: &mut Decoder<R>,
    data: &[u8],
    info: &TiffInfo,
    alloc_pref: AllocPref,
    stop: &dyn Stop,
) -> Result<Option<(DecodingResult, usize)>> {
    if info.compression != Some(7) {
        return Ok(None);
    }
    let (width, height) = (info.width, info.height);
    let photometric = info.photometric.or(match info.color_type {
        TiffColorType::Gray(_) => Some(1),
        TiffColorType::RGB(_) | TiffColorType::RGBA(_) => Some(2),
        _ => None,
    });
    let samples = usize::from(info.samples_per_pixel.unwrap_or(1));
    let mut uint = |tag: Tag| -> Option<u64> {
        decoder
            .find_tag(tag)
            .ok()
            .flatten()
            .and_then(|v| v.into_u64().ok())
    };
    let planes = match (uint(Tag::PlanarConfiguration), samples, photometric) {
        (None | Some(1) | Some(2), 1, Some(0 | 1 | 3 | 4))
        | (None | Some(1), 3, Some(2 | 6))
        | (None | Some(1), 4, Some(2 | 5)) => 1,
        (Some(2), 3, Some(2 | 6)) | (Some(2), 4, Some(2 | 5)) | (Some(2), 5, Some(5)) => samples,
        _ => return Ok(None),
    };
    let chunk_channels = samples / planes;
    let channels = usize::from(info.color_type.num_samples()) / planes;
    if channels != chunk_channels && (channels, chunk_channels) != (3, 4) {
        return Ok(None);
    }
    let tiled = uint(Tag::TileWidth).is_some() || uint(Tag::TileLength).is_some();
    let rows_per_strip = uint(Tag::RowsPerStrip);
    let (tile_width, tile_length) = if tiled {
        match (uint(Tag::TileWidth), uint(Tag::TileLength)) {
            (Some(w), Some(l)) if w > 0 && l > 0 => (w, l),
            _ => return Ok(None),
        }
    } else {
        (
            u64::from(width),
            rows_per_strip
                .unwrap_or(u64::from(height))
                .clamp(1, u64::from(height)),
        )
    };

    let vec_tag = |decoder: &mut Decoder<R>, tag: Tag| -> Option<Vec<u64>> {
        decoder
            .find_tag(tag)
            .ok()
            .flatten()
            .and_then(|v| v.into_u64_vec().ok())
    };
    if planes > 1
        && photometric == Some(6)
        && vec_tag(decoder, Tag::ChromaSubsampling).as_deref() != Some(&[1, 1])
    {
        return Ok(None);
    }
    let bits = vec_tag(decoder, Tag::BitsPerSample).unwrap_or_else(|| alloc::vec![1]);
    let precision: u8 = match bits.first() {
        Some(&b @ (8 | 12)) if bits.iter().all(|&x| x == b) => b as u8,
        _ => return Ok(None),
    };
    // libtiff's rule: a tiled page without TileOffsets takes them from StripOffsets.
    let (offsets, counts) = if tiled {
        (
            vec_tag(decoder, Tag::TileOffsets).or_else(|| vec_tag(decoder, Tag::StripOffsets)),
            vec_tag(decoder, Tag::TileByteCounts)
                .or_else(|| vec_tag(decoder, Tag::StripByteCounts)),
        )
    } else {
        (
            vec_tag(decoder, Tag::StripOffsets),
            vec_tag(decoder, Tag::StripByteCounts),
        )
    };
    let (Some(offsets), Some(counts)) = (offsets, counts) else {
        return Ok(None);
    };
    let tables = decoder
        .find_tag(Tag::JPEGTables)
        .ok()
        .flatten()
        .and_then(|v| v.into_u8_vec().ok());

    let (w, h) = (u64::from(width), u64::from(height));
    let across = w.div_ceil(tile_width);
    let down = h.div_ceil(tile_length);
    let chunks_per_plane = across * down;
    if chunks_per_plane.checked_mul(planes as u64) != Some(offsets.len() as u64)
        || counts.len() != offsets.len()
    {
        return Ok(None);
    }

    let row_bytes = (width as usize)
        .checked_mul(channels)
        .ok_or_else(|| at!(TiffError::LimitExceeded("JPEG page row too large".into())))?;
    let plane_len = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| at!(TiffError::LimitExceeded("JPEG page too large".into())))?;
    let len = plane_len
        .checked_mul(planes)
        .ok_or_else(|| at!(TiffError::LimitExceeded("JPEG page too large".into())))?;
    let mut out = if precision == 8 {
        Samples::U8(vec_zeroed(alloc_pref, true, len)?)
    } else {
        Samples::U16(vec_zeroed(alloc_pref, true, len)?)
    };

    let format = if channels == 1 {
        PixelFormat::Gray
    } else {
        PixelFormat::Rgb
    };
    let target = if precision == 12 {
        OutputTarget::Native16
    } else {
        OutputTarget::Srgb8
    };
    let jpeg = zenjpeg::decoder::Decoder::new()
        .with_output(Output::Pixels {
            format: Some(format),
            target,
        })
        .auto_orient(false)
        .num_threads(1);
    let mut merged = Vec::new();
    let mut checked_header: Option<(usize, &[u8], bool)> = None;
    for (i, (&offset, &count)) in offsets.iter().zip(&counts).enumerate() {
        stop.check().map_err(|e| at!(TiffError::from(e)))?;
        let i = i as u64;
        let tile = i % chunks_per_plane;
        let plane_start = (i / chunks_per_plane) as usize * plane_len;
        let x0 = (tile % across) * tile_width;
        let y0 = (tile / across) * tile_length;
        let cols = tile_width.min(w - x0) as usize;
        let rows = tile_length.min(h - y0) as usize;
        if count == 0 {
            // Absent (sparse) chunk: zero samples, as GDAL and tifffile decode it.
            continue;
        }
        let chunk = usize::try_from(offset)
            .ok()
            .zip(usize::try_from(count).ok())
            .and_then(|(o, c)| data.get(o..o.checked_add(c)?))
            .ok_or_else(|| {
                at!(TiffError::Truncated(
                    "JPEG chunk past the end of the file".into()
                ))
            })?;
        // Shared tables: JPEGTables minus its EOI, then the chunk minus its SOI.
        let (stream, chunk_bytes, table_len) = match tables.as_deref() {
            Some(t) if t.len() >= 4 && chunk.len() >= 2 && chunk[..2] == [0xFF, 0xD8] => {
                let table_len = t.len() - 2;
                let chunk_bytes = &chunk[2..];
                merged.truncate(table_len);
                if merged.is_empty() {
                    merged.extend_from_slice(&t[..table_len]);
                }
                merged.extend_from_slice(chunk_bytes);
                (&merged[..], chunk_bytes, table_len)
            }
            _ => (chunk, chunk, 0),
        };
        let raw_components = if let Some((_, _, raw)) = checked_header
            .filter(|(len, header, _)| *len == table_len && chunk_bytes.starts_with(header))
        {
            raw
        } else {
            let info = jpeg.read_info(stream).map_err(|e| decode_error(i, e))?;
            if usize::from(info.num_components()) != chunk_channels || info.precision() != precision
            {
                return Ok(None);
            }
            // TIFF RGB usually stores JPEG RGB directly. A tile with a different source
            // color space keeps its component values, as libtiff does with JPEG color
            // conversion disabled. Four-component TIFFs likewise retain every component.
            let raw = chunk_channels == 4
                || (chunk_channels == 3
                    && photometric == Some(2)
                    && info.color_space() != ColorSpace::Rgb);
            // All chunks share the same table bytes. An exact match through SOS
            // reuses the color-space and precision checks without re-parsing DHT.
            if i + 1 < offsets.len() as u64 {
                checked_header = marker::iter(stream)
                    .find(|span| span.kind == MarkerKind::Sos)
                    .and_then(|span| (span.offset + 4 + span.payload.len()).checked_sub(table_len))
                    .and_then(|len| chunk_bytes.get(..len))
                    .map(|header| (table_len, header, raw));
            }
            raw
        };
        if raw_components {
            let raw = if chunk_channels == 4 {
                read_components::<4>(stream, alloc_pref, stop, i)?
            } else {
                read_components::<3>(stream, alloc_pref, stop, i)?
            };
            let Some(raw) = raw else { return Ok(None) };
            if raw.width < cols || raw.height < rows {
                return Err(at!(TiffError::Decode(alloc::format!(
                    "JPEG chunk {i} is smaller than its TIFF area"
                ))));
            }
            for row in 0..rows {
                let start = row * raw.width * chunk_channels;
                let src = &raw.pixels[start..start + cols * chunk_channels];
                let start = plane_start + (y0 as usize + row) * row_bytes + x0 as usize * channels;
                let end = start + cols * channels;
                let values = src
                    .chunks_exact(chunk_channels)
                    .flat_map(|px| &px[..channels]);
                match &mut out {
                    Samples::U8(dst) => {
                        for (d, &v) in dst[start..end].iter_mut().zip(values) {
                            *d = v as u8;
                        }
                    }
                    Samples::U16(dst) => {
                        for (d, &v) in dst[start..end].iter_mut().zip(values) {
                            *d = v;
                        }
                    }
                }
            }
            continue;
        }
        let decoded = jpeg.decode(stream, stop).map_err(|e| decode_error(i, e))?;
        let (dw, dh) = decoded.dimensions();
        let (dw, dh) = (dw as usize, dh as usize);
        let short = |n: usize| dw < cols || dh < rows || n < dw * dh * channels;
        let too_small = || {
            at!(TiffError::Decode(alloc::format!(
                "JPEG chunk {i} is {dw}x{dh}, smaller than its {cols}x{rows} area"
            )))
        };
        match &mut out {
            Samples::U8(out) => {
                let pixels = decoded.pixels_u8().ok_or_else(|| {
                    at!(TiffError::Decode("JPEG chunk has no 8-bit output".into()))
                })?;
                if short(pixels.len()) {
                    return Err(too_small());
                }
                copy_area(
                    &mut out[plane_start..],
                    pixels,
                    dw,
                    cols,
                    rows,
                    x0,
                    y0,
                    row_bytes,
                    channels,
                );
            }
            Samples::U16(out) => {
                let pixels = decoded.pixels_u16().ok_or_else(|| {
                    at!(TiffError::Decode("JPEG chunk has no 16-bit output".into()))
                })?;
                if short(pixels.len()) {
                    return Err(too_small());
                }
                copy_area(
                    &mut out[plane_start..],
                    pixels,
                    dw,
                    cols,
                    rows,
                    x0,
                    y0,
                    row_bytes,
                    channels,
                );
            }
        }
    }
    if photometric == Some(0) {
        match &mut out {
            Samples::U8(out) => out.iter_mut().for_each(|v| *v = !*v),
            Samples::U16(out) => out.iter_mut().for_each(|v| *v = 4095 - *v),
        }
    }
    let result = match out {
        Samples::U8(out) => DecodingResult::U8(out),
        Samples::U16(out) => DecodingResult::U16(out),
    };
    Ok(Some((result, planes)))
}

fn decode_error(i: u64, error: zenjpeg::decoder::Error) -> whereat::At<TiffError> {
    match error.kind() {
        zenjpeg::decoder::ErrorKind::Cancelled(reason) => at!(TiffError::Stopped(*reason)),
        _ => at!(TiffError::Decode(alloc::format!("JPEG chunk {i}: {error}"))),
    }
}

struct RawChunk {
    width: usize,
    height: usize,
    pixels: Vec<u16>,
}

fn read_components<const N: usize>(
    stream: &[u8],
    alloc_pref: AllocPref,
    stop: &dyn Stop,
    i: u64,
) -> Result<Option<RawChunk>> {
    let pulse = how_far::StopOnly::borrowed(stop);
    let decoder = zenjpeg::decoder::Decoder::new()
        .with_output(Output::Source {
            format: Rows::Components16,
            via: Reconstruction::Native,
        })
        .auto_orient(false)
        .num_threads(1);
    let mut reader = match decoder.scanline_reader_with_pulse(stream, Some(&pulse)) {
        Ok(reader) => reader,
        Err(e)
            if matches!(
                e.kind(),
                zenjpeg::decoder::ErrorKind::UnsupportedFeature { .. }
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(decode_error(i, e)),
    };
    let (width, height) = (reader.width() as usize, reader.height() as usize);
    let len = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(N))
        .ok_or_else(|| {
            at!(TiffError::LimitExceeded(
                "JPEG chunk buffer too large".into()
            ))
        })?;
    let mut pixels = vec_zeroed::<u16>(alloc_pref, true, len)?;
    let output = imgref::ImgRefMut::new(pixels.as_chunks_mut::<N>().0, width, height);
    match reader.read_rows_components16(output) {
        Ok(rows) if rows == height => Ok(Some(RawChunk {
            width,
            height,
            pixels,
        })),
        Ok(_) => Err(at!(TiffError::Truncated(alloc::format!(
            "JPEG chunk {i} has incomplete rows"
        )))),
        Err(e)
            if matches!(
                e.kind(),
                zenjpeg::decoder::ErrorKind::UnsupportedFeature { .. }
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(decode_error(i, e)),
    }
}

/// The page's samples, at the JPEG's precision.
enum Samples {
    U8(alloc::vec::Vec<u8>),
    U16(alloc::vec::Vec<u16>),
}

/// Copies a decoded chunk's visible `cols` x `rows` area to (`x0`, `y0`) of the page.
#[allow(clippy::too_many_arguments)]
fn copy_area<T: Copy>(
    out: &mut [T],
    pixels: &[T],
    chunk_width: usize,
    cols: usize,
    rows: usize,
    x0: u64,
    y0: u64,
    row_samples: usize,
    channels: usize,
) {
    for r in 0..rows {
        let src = &pixels[r * chunk_width * channels..][..cols * channels];
        let dst = (y0 as usize + r) * row_samples + x0 as usize * channels;
        out[dst..dst + cols * channels].copy_from_slice(src);
    }
}
