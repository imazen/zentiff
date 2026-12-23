//! Streaming Zstandard for strips and tiles larger than the scratch budget.
use std::io::{self, Cursor, Read};

use super::stream::CheckedReader;
use crate::tiff::{TiffError, TiffResult};

// The streaming decoder takes an owned stop token. A synchronous TIFF job
// borrows one. Poll each block refill, including tiny, high-expansion RLE
// blocks, and recover the original reason across the codec's I/O errors.
struct Source<'a, R> {
    reader: R,
    stop: Option<&'a dyn enough::Stop>,
    stopped: Option<enough::StopReason>,
}

impl<R: Read> Read for Source<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(stop) = self.stop {
            if let Err(reason) = stop.check() {
                self.stopped = Some(reason);
                return Err(crate::tiff::error::stopped_io(reason));
            }
        }
        self.reader.read(buf)
    }
}

struct Stream<'a, R: Read>(zenzstd::stream::Decoder<Source<'a, R>>);

impl<R: Read> Read for Stream<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let result = self.0.read(buf);
        if let Some(reason) = self.0.get_ref().stopped {
            return Err(crate::tiff::error::stopped_io(reason));
        }
        result
    }
}

pub(super) fn reader<'a>(
    mut reader: impl Read + 'a,
    window_limit: usize,
    output_limit: usize,
    stop: &'a dyn enough::Stop,
) -> TiffResult<impl Read + 'a> {
    stop.check()?;
    // The codec caps emitted bytes, but can retain the entire history window
    // before emitting any. Bound it before initialization (RFC 8878 §3.1.1).
    let mut header = [0u8; 18];
    reader.read_exact(&mut header[..5])?;
    let descriptor = header[4];
    let single = descriptor & 0x20 != 0;
    let dict_bytes = [0, 1, 2, 4][usize::from(descriptor & 3)];
    let size_bytes = [usize::from(single), 2, 4, 8][usize::from(descriptor >> 6)];
    let start = 5 + usize::from(!single) + dict_bytes;
    let end = start + size_bytes;
    reader.read_exact(&mut header[5..end])?;
    let window = if single {
        let mut bytes = [0u8; 8];
        bytes[..size_bytes].copy_from_slice(&header[start..end]);
        u64::from_le_bytes(bytes) + if size_bytes == 2 { 256 } else { 0 }
    } else {
        let base = 1u64 << (10 + (header[5] >> 3));
        base + (base / 8) * u64::from(header[5] & 7)
    };
    if window > window_limit as u64 {
        return Err(TiffError::LimitsExceeded);
    }

    // Replay the header without polling so construction cannot swallow a
    // one-shot stop. Only the block data needs refill checks.
    let source = Source {
        reader: Cursor::new(header).take(end as u64).chain(reader),
        stop: None,
        stopped: None,
    };
    let mut decoder =
        zenzstd::stream::Decoder::new(source)?.with_max_output_size(Some(output_limit));
    decoder.get_mut().stop = Some(stop);
    Ok(CheckedReader::new(Stream(decoder), stop))
}
