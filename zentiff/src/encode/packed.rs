//! Inverse of the decoder's unsigned, right-aligned sample unpacking.

use crate::{Result, TiffError};
use enough::Stop;
use whereat::at;
use zenpixels::SampleLayout;

pub(super) fn pack(
    data: &[u8],
    row_bytes: usize,
    layout: SampleLayout,
    stop: &dyn Stop,
) -> Result<Vec<u8>> {
    let size = layout.sample().byte_size();
    let bits = layout.effective_bits();
    let mask = (1u64 << bits) - 1;
    // The packed rows, including their last padding bytes, cannot be
    // larger than the corresponding input words.
    let mut out = crate::alloc_util::vec_with_capacity(Default::default(), true, data.len())?;
    for row in data.chunks_exact(row_bytes) {
        let mut pending = 0u64;
        let mut used = 0u8;
        for (i, word) in row.chunks_exact(size).enumerate() {
            if i % 8192 == 0 {
                stop.check().map_err(|e| at!(TiffError::from(e)))?;
            }
            let value = match word {
                [x] => u64::from(*x),
                [a, b] => u64::from(u16::from_ne_bytes([*a, *b])),
                [a, b, c, d] => u64::from(u32::from_ne_bytes([*a, *b, *c, *d])),
                _ => {
                    return Err(at!(TiffError::InvalidInput(
                        "unsupported packed TIFF sample".into()
                    )));
                }
            };
            // TIFF 24-bit integers are three bytes in file byte order.
            // All other odd depths form an MSB-first bit stream.
            if bits == 24 && cfg!(target_endian = "little") {
                out.extend_from_slice(&word[..3]);
                continue;
            }
            pending = (pending << bits) | (value & mask);
            used += bits;
            while used >= 8 {
                used -= 8;
                out.push((pending >> used) as u8);
            }
        }
        if used != 0 {
            out.push((pending << (8 - used)) as u8);
        }
    }
    Ok(out)
}
