use crate::fax_backend::{BitReader, Bits};

enum Entry<T: Copy + 'static> {
    Leaf(u8, &'static [Option<(T, u8)>]),
    Value(T, u8),
    Prefix(u8, &'static [Entry<T>]),
}
impl<T: Copy> Entry<T> {
    fn find(&self, reader: &mut impl BitReader) -> Option<T> {
        match *self {
            Entry::Value(val, len) => {
                reader.consume(len).ok()?;
                Some(val)
            }
            Entry::Leaf(width, lut) => {
                let (index, available) = table_index(reader, width)?;
                let (val, len) = lut[index]?;
                if available < width && len > available {
                    return None;
                }
                reader.consume(len).ok()?;
                Some(val)
            }
            Entry::Prefix(width, lut) => {
                let (index, available) = table_index(reader, width)?;
                let entry = &lut[index];
                match *entry {
                    // The mode table has a legacy EOF shortcut: a full
                    // seven-bit lookup can recognize the twelve-bit marker.
                    Entry::Value(val, len) if available == width || len <= available => {
                        reader.consume(len).ok()?;
                        Some(val)
                    }
                    Entry::Value(..) => None,
                    _ if available == width => {
                        reader.consume(width).ok()?;
                        entry.find(reader)
                    }
                    _ => None,
                }
            }
        }
    }
}

fn table_index(reader: &impl BitReader, width: u8) -> Option<(usize, u8)> {
    match reader.peek(width) {
        Some(index) => Some((usize::from(index), width)),
        None => short_table_index(reader, width),
    }
}

#[cold]
fn short_table_index(reader: &impl BitReader, width: u8) -> Option<(usize, u8)> {
    // A short code can finish before the end of the table's lookup window.
    // Extend only the table index. For a short lookup, the caller checks the
    // actual code length against the available bits before consuming it.
    for available in (1..width).rev() {
        if let Some(prefix) = reader.peek(available) {
            return Some((usize::from(prefix) << (width - available), available));
        }
    }
    None
}

pub const EDFB_HALF: Bits = Bits { data: 1, len: 12 };
pub const EOL: Bits = Bits { data: 1, len: 12 };

#[derive(Copy, Clone, Debug)]
pub enum Mode {
    Pass,
    Horizontal,
    Vertical(i8),
    Extension,
    EOF,
}

include!("bitmaps.rs");
