//! Positional reconstruction of stored TIFF rectangles.

use super::{
    DECODE_SCRATCH_BYTES, TiffColorType, TiffDecodeConfig, derive_tiff_limits, descriptor_for,
    descriptor_with_icc, read_u16_tag,
};
use crate::alloc_util::alloc_zeroed;
use crate::tiff;
use crate::{Result, TiffError};
use alloc::sync::Arc;
use enough::Stop;
use tiff::decoder::{Decoder, DecodingResult};
use tiff::{ColorType, tags::Tag};
use whereat::at;
use zencodec::image::{ImageGeometry, ImageInterpretation, ImageOutput};
use zencodec::source::ReadAt;
use zencodec_io::ReadAtReader;
use zenpixels::{ColorOrigin, ColorSpace, Orientation, PixelBuf, PixelRect};

/// Decode a stored-coordinate region of a zero-based main IFD from a positional source.
///
/// Supports unsigned 8-bit chunky grayscale and RGB with uncompressed, LZW, Deflate or PackBits
/// strips or tiles, according to the enabled compression features. Orientation and ICC describe
/// the stored samples. Image header and chunk tables are read before the crop. Only intersecting
/// compressed chunks are read, and each is reconstructed in full where the compression requires it.
///
/// This uses one worker. Decoded scratch is bounded by the nominal strip or tile width times
/// height times bytes per pixel. The decoded crop and that scratch must fit the memory budget
/// alongside the backend's bounded intermediate buffer.
#[track_caller]
pub fn decode_region(
    source: impl ReadAt,
    page: u32,
    region: PixelRect,
    config: &TiffDecodeConfig,
    cancel: &dyn Stop,
) -> Result<ImageOutput> {
    cancel
        .check()
        .map_err(|error| at!(TiffError::from(error)))?;
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        decode_region_inner(ReadAtReader::new(source), page, region, config, cancel)
    }))
    .map_err(|_| {
        at!(TiffError::Decode(
            "TIFF region decoder panicked on malformed data".into()
        ))
    })?
}

fn decode_region_inner(
    source: ReadAtReader<impl ReadAt>,
    page: u32,
    region: PixelRect,
    config: &TiffDecodeConfig,
    cancel: &dyn Stop,
) -> Result<ImageOutput> {
    let mut limits = derive_tiff_limits(config);
    let mut decoder = Decoder::new(source)
        .map_err(|error| at!(TiffError::from_tiff(error)))?
        .with_limits(limits.clone());
    for _ in 0..page {
        cancel
            .check()
            .map_err(|error| at!(TiffError::from(error)))?;
        decoder
            .next_image()
            .map_err(|error| at!(TiffError::from_tiff(error)))?;
    }
    let (width, height) = decoder
        .dimensions()
        .map_err(|error| at!(TiffError::from_tiff(error)))?;
    let color = decoder
        .colortype()
        .map_err(|error| at!(TiffError::from_tiff(error)))?;
    let geometry = ImageGeometry {
        canvas_width: width,
        canvas_height: height,
        region,
    };
    geometry
        .validate()
        .map_err(|error| at!(TiffError::InvalidInput(error.to_string())))?;
    config.validate(width, height, 0, 0)?;

    let planar = read_u16_tag(&mut decoder, Tag::PlanarConfiguration).unwrap_or(1);
    let compression = read_u16_tag(&mut decoder, Tag::Compression).unwrap_or(1);
    let samples = decoder
        .find_tag_unsigned_vec::<u16>(Tag::SampleFormat)
        .map_err(|error| at!(TiffError::from_tiff(error)))?;
    if !matches!(color, ColorType::Gray(8) | ColorType::RGB(8))
        || planar != 1
        || !matches!(compression, 1 | 5 | 8 | 32773 | 32946)
        || samples.is_some_and(|samples| samples.iter().any(|&n| n != 1) || samples.is_empty())
        || read_u16_tag(&mut decoder, Tag::SamplesPerPixel).unwrap_or(1) != color.num_samples()
    {
        return Err(at!(TiffError::UnsupportedFeature(
            "TIFF region decode requires unsigned 8-bit chunky gray or RGB with a supported compression".into()
        )));
    }

    let (cw, ch) = decoder.chunk_dimensions();
    if cw == 0 || ch == 0 {
        return Err(at!(TiffError::Decode("zero-sized TIFF chunk".into())));
    }
    let channels = u64::from(color.num_samples());
    let crop_bytes = u64::from(region.width)
        .saturating_mul(u64::from(region.height))
        .saturating_mul(channels);
    let chunk_bytes = u64::from(cw)
        .saturating_mul(u64::from(ch))
        .saturating_mul(channels);
    if chunk_bytes > limits.decoding_buffer_size as u64 {
        return Err(at!(TiffError::LimitExceeded(
            "decoded TIFF chunk exceeds backend limit".into()
        )));
    }
    if let Some(max) = config.max_memory_bytes {
        let intermediate = max
            .checked_sub(
                crop_bytes
                    .saturating_add(chunk_bytes)
                    .saturating_add(DECODE_SCRATCH_BYTES),
            )
            .ok_or_else(|| {
                at!(TiffError::LimitExceeded(
                    "TIFF region and one decoded chunk exceed the memory limit".into(),
                ))
            })?;
        let intermediate = usize::try_from(intermediate).unwrap_or(usize::MAX);
        limits.intermediate_buffer_size = limits.intermediate_buffer_size.min(intermediate);
        decoder = decoder.with_limits(limits);
    }

    let icc = decoder
        .get_tag_u8_vec(Tag::IccProfile)
        .ok()
        .filter(|bytes| !bytes.is_empty());
    let color = TiffColorType::from_tiff(color);
    let format = descriptor_with_icc(descriptor_for(color, false), color, icc.as_deref())?;
    let orientation = read_u16_tag(&mut decoder, Tag::Orientation)
        .and_then(|value| u8::try_from(value).ok())
        .and_then(Orientation::from_exif)
        .unwrap_or_default();
    let len = usize::try_from(crop_bytes).map_err(|_| at!(TiffError::IntSizeOverflow))?;
    let mut destination = alloc_zeroed(config.alloc_pref, true, len)?;
    let bpp = channels as usize;
    let right = region.x + region.width;
    let bottom = region.y + region.height;
    let columns = width.div_ceil(cw);
    for row in region.y / ch..=(bottom - 1) / ch {
        for column in region.x / cw..=(right - 1) / cw {
            cancel
                .check()
                .map_err(|error| at!(TiffError::from(error)))?;
            let index = row
                .checked_mul(columns)
                .and_then(|n| n.checked_add(column))
                .ok_or_else(|| at!(TiffError::IntSizeOverflow))?;
            let DecodingResult::U8(chunk) = decoder
                .read_chunk(index)
                .map_err(|error| at!(TiffError::from_tiff(error)))?
            else {
                return Err(at!(TiffError::Decode(
                    "unexpected TIFF region sample type".into()
                )));
            };
            let (x, y) = (column * cw, row * ch);
            let (chunk_width, chunk_height) = (cw.min(width - x), ch.min(height - y));
            let (left, top) = (x.max(region.x), y.max(region.y));
            let bytes = (right.min(x + chunk_width) - left) as usize * bpp;
            for py in top..bottom.min(y + chunk_height) {
                let from = ((py - y) as usize * chunk_width as usize + (left - x) as usize) * bpp;
                let to = ((py - region.y) as usize * region.width as usize
                    + (left - region.x) as usize)
                    * bpp;
                let pixels = chunk.get(from..from + bytes).ok_or_else(|| {
                    at!(TiffError::Decode(
                        "decoded TIFF chunk has a short row".into()
                    ))
                })?;
                destination[to..to + bytes].copy_from_slice(pixels);
            }
        }
    }
    let mut pixels = PixelBuf::from_typed(destination, region.width, region.height, format)
        .map_err(|error| error.map_error(TiffError::from))?;
    if let Some(icc) = icc {
        let source = match pixels.format().color() {
            ColorSpace::Icc { profile, .. } => profile.clone(),
            _ => Arc::from(icc),
        };
        pixels = pixels.with_origin(ColorOrigin::from_icc(source));
    }
    cancel
        .check()
        .map_err(|error| at!(TiffError::from(error)))?;
    ImageOutput::packed(
        pixels,
        Vec::new(),
        ImageInterpretation::packed(geometry, orientation),
    )
    .map_err(|error| error.map_error(|error| TiffError::Decode(error.to_string())))
}
