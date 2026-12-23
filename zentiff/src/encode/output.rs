//! A seekable, fallible output buffer. TIFF patches offsets after writing the
//! image, so the limit is on the greatest end position, not the sum of writes.

use std::io::{self, Cursor, Seek, SeekFrom, Write};

#[derive(Default)]
pub(crate) struct Output {
    cursor: Cursor<Vec<u8>>,
    #[cfg(feature = "zencodec")]
    limits: Option<zencodec::ResourceLimits>,
    #[cfg(feature = "zencodec")]
    working: u64,
}

impl Output {
    #[cfg(feature = "zencodec")]
    pub(crate) fn limited(limits: Option<zencodec::ResourceLimits>, working: u64) -> Self {
        Self {
            limits,
            working,
            ..Self::default()
        }
    }

    pub(crate) fn into_inner(self) -> Vec<u8> {
        self.cursor.into_inner()
    }

    fn ceiling(&self, end: u64) -> io::Result<u64> {
        #[cfg(feature = "zencodec")]
        if let Some(limits) = self.limits {
            limits.check_output_size(end).map_err(io::Error::other)?;
            let available = limits
                .max_memory_bytes
                .unwrap_or(u64::MAX)
                .saturating_sub(self.working);
            if end > available {
                return Err(io::Error::other(zencodec::LimitExceeded::Memory {
                    actual: self.working.saturating_add(end),
                    max: limits.max_memory_bytes.unwrap_or(u64::MAX),
                }));
            }
            return Ok(available.min(limits.max_output_bytes.unwrap_or(u64::MAX)));
        }
        let _ = end;
        Ok(u64::MAX)
    }
}

impl Write for Output {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let end = self
            .cursor
            .position()
            .checked_add(data.len() as u64)
            .ok_or(io::ErrorKind::OutOfMemory)?;
        let ceiling = usize::try_from(self.ceiling(end)?).unwrap_or(usize::MAX);
        let end = usize::try_from(end).map_err(|_| io::ErrorKind::OutOfMemory)?;
        let buf = self.cursor.get_mut();
        if end > buf.capacity() {
            let capacity = buf
                .capacity()
                .saturating_mul(2)
                .max(256)
                .max(end)
                .min(ceiling);
            buf.try_reserve_exact(capacity - buf.len())
                .map_err(|_| io::ErrorKind::OutOfMemory)?;
        }
        self.cursor.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Output {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.cursor.seek(pos)
    }
}

#[cfg(all(test, feature = "zencodec"))]
mod tests {
    use super::*;

    #[test]
    fn extent_is_checked_before_growth_and_allows_backpatches() {
        let limits = zencodec::ResourceLimits::none().with_max_output(8);
        let mut dst = Output::limited(Some(limits), 0);
        dst.write_all(&[7; 8]).unwrap();
        dst.rewind().unwrap();
        dst.write_all(&[1; 4]).unwrap();
        let cap = dst.cursor.get_ref().capacity();
        let error = dst.write_all(&[5; 9]).unwrap_err();
        assert!(matches!(
            error
                .get_ref()
                .unwrap()
                .downcast_ref::<zencodec::LimitExceeded>(),
            Some(zencodec::LimitExceeded::OutputSize { actual: 13, max: 8 })
        ));
        assert_eq!(dst.cursor.get_ref().capacity(), cap);
        assert_eq!(dst.into_inner(), [1, 1, 1, 1, 7, 7, 7, 7]);
    }
}
