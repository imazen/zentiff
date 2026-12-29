//! JPEG streams reconstructed from old-style TIFF tags and fallback tiles.
//! The TIFF layer applies photometric conversion, so keep the frame's original
//! components in their original order. Orientation also belongs to the TIFF.

use crate::tiff::{TiffError, TiffFormatError, TiffResult};
use zenjpeg::decoder::{Decoder, Output, Reconstruction, Rows};

fn corrupt(message: &str) -> TiffError {
    TiffError::FormatError(TiffFormatError::CompressedDataCorrupt(message.into()))
}

pub(super) fn decode(
    stream: &[u8],
    bits: u8,
    limit: usize,
    stop: &dyn enough::Stop,
) -> TiffResult<Vec<u8>> {
    if limit == 0 || stream.len() > limit {
        return Err(TiffError::LimitsExceeded);
    }
    let pulse = how_far::StopOnly::borrowed(stop);
    let mut reader = Decoder::new()
        .with_output(Output::Source {
            format: Rows::Components16,
            via: Reconstruction::Native,
        })
        .auto_orient(false)
        .num_threads(1)
        .max_pixels(limit as u64)
        .max_memory(limit as u64)
        .scanline_reader_with_pulse(stream, Some(&pulse))?;
    // Extended precision is handled by the native page decoder. This byte
    // reader must never silently truncate a higher-precision component.
    if bits != 8 || reader.sample_precision() != 8 {
        return Err(corrupt("expected an 8-bit TIFF JPEG stream"));
    }
    let width = reader.width() as usize;
    let height = reader.height() as usize;
    let channels = usize::from(reader.num_components());
    let stride = width
        .checked_mul(channels)
        .ok_or(TiffError::LimitsExceeded)?;
    let len = height
        .checked_mul(stride)
        .ok_or(TiffError::LimitsExceeded)?;
    if len == 0 || len > limit {
        return Err(TiffError::LimitsExceeded);
    }

    // Keep the native-u16 staging area to a few rows rather than a second
    // entire image. ImgRefMut strides count pixels, not individual samples.
    let rows = (16384.min(limit / 2) / stride).max(1).min(height);
    let batch = rows * stride;
    if batch > limit / 2 {
        return Err(TiffError::LimitsExceeded);
    }
    let mut scratch = bytemuck::allocation::try_zeroed_vec::<u16>(batch)
        .map_err(|_| TiffError::LimitsExceeded)?;
    let mut out = Vec::new();
    out.try_reserve_exact(len)
        .map_err(|_| TiffError::LimitsExceeded)?;
    for y in (0..height).step_by(rows) {
        stop.check()?;
        let n = rows.min(height - y);
        let buf = &mut scratch[..n * stride];
        macro_rules! read_components {
            ($channels:literal) => {
                reader.read_rows_components16(imgref::ImgRefMut::new(
                    buf.as_chunks_mut::<$channels>().0,
                    width,
                    n,
                ))?
            };
        }
        let read = match channels {
            1 => read_components!(1),
            2 => read_components!(2),
            3 => read_components!(3),
            4 => read_components!(4),
            _ => return Err(corrupt("unsupported JPEG component count")),
        };
        if read != n {
            return Err(corrupt("incomplete JPEG component rows"));
        }
        out.extend(buf.iter().map(|&v| v as u8));
    }
    Ok(out)
}
