//! fax's owned StopCheck requires a 'static closure. Use its fallible input
//! iterator for a borrowed token so even a single long scanline can stop.
use enough::{Stop, StopReason};

pub(super) fn bytes<'a>(
    data: &'a [u8],
    stop: &'a dyn Stop,
) -> impl Iterator<Item = Result<u8, StopReason>> + 'a {
    data.iter().enumerate().map(move |(i, &byte)| {
        if i % 4096 == 0 {
            stop.check()?;
        }
        Ok(byte)
    })
}
