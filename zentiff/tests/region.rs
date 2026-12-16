#![cfg(feature = "collections")]

include!("../src/backends.rs");

use enough::Unstoppable;
use std::io;
use std::ops::Range;
use zencodec::source::ReadAt;
use zenpixels::{Orientation, PixelRect};
use zentiff::{TiffDecodeConfig, TiffError, decode, decode_region};

struct Trace<'a> {
    data: &'a [u8],
    reads: &'a mut Vec<Range<u64>>,
}

impl ReadAt for Trace<'_> {
    type Error = io::Error;

    fn len(&mut self) -> io::Result<u64> {
        Ok(self.data.len() as u64)
    }

    fn read_exact_at(&mut self, offset: u64, out: &mut [u8]) -> io::Result<()> {
        let start = usize::try_from(offset).unwrap();
        let end = start + out.len();
        let bytes = self
            .data
            .get(start..end)
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        out.copy_from_slice(bytes);
        self.reads.push(offset..end as u64);
        Ok(())
    }
}

fn fixture(tiled: bool) -> (Vec<u8>, Vec<Range<u64>>) {
    let (width, height) = (35u32, 20u32);
    let (cw, ch, channels) = if tiled { (16, 16, 3) } else { (width, 6, 1) };
    let columns = width.div_ceil(cw);
    let rows = height.div_ceil(ch);
    let n = columns * rows;
    let mut tags = vec![
        (256, 4, 1, width),
        (257, 4, 1, height),
        (258, 3, channels, 8),
        (259, 3, 1, 1),
        (262, 3, 1, if tiled { 2 } else { 1 }),
        (274, 3, 1, 6),
        (277, 3, 1, channels),
    ];
    if tiled {
        tags.extend([
            (322, 4, 1, cw),
            (323, 4, 1, ch),
            (324, 4, n, 0),
            (325, 4, n, 0),
        ]);
    } else {
        tags.extend([(273, 4, n, 0), (278, 4, 1, ch), (279, 4, n, 0)]);
    }
    tags.sort_unstable();
    let table_end = 8 + 2 + 12 * tags.len() as u32 + 4;
    let table_start = table_end + if tiled { 6 } else { 0 };
    let mut data = b"II\x2a\0\x08\0\0\0".to_vec();
    data.extend_from_slice(&(tags.len() as u16).to_le_bytes());
    for (tag, typ, count, mut value) in tags {
        value = match tag {
            258 if tiled => table_end,
            273 | 324 => table_start,
            279 | 325 => table_start + 4 * n,
            _ => value,
        };
        data.extend_from_slice(&(tag as u16).to_le_bytes());
        data.extend_from_slice(&(typ as u16).to_le_bytes());
        data.extend_from_slice(&count.to_le_bytes());
        data.extend_from_slice(&value.to_le_bytes());
    }
    data.extend_from_slice(&0u32.to_le_bytes());
    if tiled {
        data.extend_from_slice(&[8, 0, 8, 0, 8, 0]);
    }
    let lengths: Vec<_> = (0..rows)
        .flat_map(|row| {
            let h = if tiled { ch } else { ch.min(height - row * ch) };
            core::iter::repeat_n(cw * h * channels, columns as usize)
        })
        .collect();
    let mut position = table_start + 8 * n;
    let mut ranges = Vec::new();
    for &length in &lengths {
        data.extend_from_slice(&position.to_le_bytes());
        ranges.push(u64::from(position)..u64::from(position + length));
        position += length;
    }
    for &length in &lengths {
        data.extend_from_slice(&length.to_le_bytes());
    }
    for (index, length) in lengths.into_iter().enumerate() {
        data.extend((0..length).map(|i| ((i + index as u32 * 67) % 251) as u8));
    }
    (data, ranges)
}

#[test]
fn reads_only_intersecting_strips_and_tiles_including_edge_chunks() {
    let config = TiffDecodeConfig::default();
    for (tiled, region, selected, expected_bytes) in [
        (
            false,
            PixelRect {
                x: 10,
                y: 16,
                width: 17,
                height: 4,
            },
            [2, 3],
            [210, 70],
        ),
        (
            true,
            PixelRect {
                x: 32,
                y: 15,
                width: 3,
                height: 5,
            },
            [2, 5],
            [768, 192],
        ),
    ] {
        let (data, extents) = fixture(tiled);
        let full = decode(&data, &config, &Unstoppable).unwrap();
        let mut reads = Vec::new();
        let result = decode_region(
            Trace {
                data: &data,
                reads: &mut reads,
            },
            0,
            region,
            &config,
            &Unstoppable,
        )
        .unwrap();
        let interpretation = result.interpretation();
        assert_eq!(interpretation.geometry.region, region);
        assert_eq!(interpretation.geometry.canvas_width, full.info.width);
        assert_eq!(interpretation.geometry.canvas_height, full.info.height);
        assert_eq!(interpretation.orientation.unwrap(), Orientation::Rotate90);
        result
            .with_pixels(|actual| {
                let full = full.pixels.as_view();
                assert_eq!(actual.format(), full.format());
                let bpp = actual.format().layout().bytes_per_pixel();
                for y in 0..region.height {
                    let from = region.x as usize * bpp;
                    let to = from + region.width as usize * bpp;
                    assert_eq!(actual.row(y), &full.row(y + region.y)[from..to]);
                }
            })
            .unwrap();
        let mut payload_bytes = 0;
        for (i, chunk) in extents.iter().enumerate() {
            let read: u64 = reads
                .iter()
                .map(|ranges| {
                    ranges
                        .end
                        .min(chunk.end)
                        .saturating_sub(ranges.start.max(chunk.start))
                })
                .sum();
            let expected = selected
                .iter()
                .position(|&index| index == i)
                .map_or(0, |index| expected_bytes[index]);
            assert_eq!(read, expected, "payload in chunk {i}");
            payload_bytes += read;
        }
        eprintln!(
            "tiled={tiled}, reads={}, bytes={}, payload={payload_bytes}",
            reads.len(),
            reads.iter().map(|r| r.end - r.start).sum::<u64>()
        );

        let last = &extents[selected[1]];
        let last_byte = reads
            .iter()
            .filter(|range| last.contains(&range.start))
            .map(|range| range.end)
            .max()
            .unwrap();
        let cut = last_byte as usize - if tiled { (16 - 3) * 3 + 1 } else { 1 };
        let error = decode_region(
            Trace {
                data: &data[..cut],
                reads: &mut Vec::new(),
            },
            0,
            region,
            &config,
            &Unstoppable,
        )
        .unwrap_err();
        assert!(matches!(error.error(), TiffError::Truncated(_)), "{error}");
    }
}

#[cfg(feature = "deflate")]
#[test]
fn reads_a_selected_deflate_page() {
    use std::io::Cursor;
    use tiff::encoder::{Compression, DeflateLevel, TiffEncoder, colortype::Gray8};

    let mut data = Vec::new();
    let mut encoder = TiffEncoder::new(Cursor::new(&mut data))
        .unwrap()
        .with_compression(Compression::Deflate(DeflateLevel::Balanced));
    encoder.write_image::<Gray8>(1, 1, &[230]).unwrap();
    let mut image = encoder.new_image::<Gray8>(5, 4).unwrap();
    image.rows_per_strip(2).unwrap();
    image.write_data(&(0..20).collect::<Vec<u8>>()).unwrap();

    let region = PixelRect {
        x: 2,
        y: 1,
        width: 3,
        height: 3,
    };
    let output = decode_region(
        Trace {
            data: &data,
            reads: &mut Vec::new(),
        },
        1,
        region,
        &TiffDecodeConfig::default(),
        &Unstoppable,
    )
    .unwrap();
    output
        .with_pixels(|pixels| {
            assert_eq!(
                pixels.as_contiguous_bytes().unwrap(),
                [7, 8, 9, 12, 13, 14, 17, 18, 19]
            );
        })
        .unwrap();
}
