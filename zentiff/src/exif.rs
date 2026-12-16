//! Extract native TIFF metadata as a standalone, byte-preserving EXIF IFD tree.

use crate::tiff;
use alloc::{format, string::String, vec::Vec};
use std::io::{Read, Seek};
use tiff::{
    decoder::{Decoder, IfdDecoder},
    tags::{ByteOrder, IfdPointer, Tag, Type},
};

const INTEROP: Tag = Tag::Unknown(40965);
const ROOT_TAGS: &[Tag] = &[
    Tag::Unknown(269), // DocumentName
    Tag::ImageDescription,
    Tag::Make,
    Tag::Model,
    Tag::Software,
    Tag::DateTime,
    Tag::Artist,
    Tag::HostComputer,
    Tag::Copyright,
];

pub(super) fn read<R: Read + Seek>(
    decoder: &mut Decoder<R>,
    limit: usize,
    warnings: &mut Vec<String>,
) -> Option<Vec<u8>> {
    let mut blob = ExifBlob::new(decoder.byte_order(), limit);
    let (exif, gps) = {
        let mut root = decoder.image_ifd();
        (
            blob.pointer(&mut root, Tag::ExifDirectory),
            blob.pointer(&mut root, Tag::GpsDirectory),
        )
    };
    let mut exif_offset = None;
    if let Some(directory) = blob.directory(decoder, exif) {
        let interop = blob.pointer(&mut decoder.read_directory_tags(&directory), INTEROP);
        let interop_offset = blob.write_subdirectory(decoder, interop, &[INTEROP]);
        exif_offset = blob.write_table(
            &mut decoder.read_directory_tags(&directory),
            None,
            &[(INTEROP, interop_offset)],
        );
    }
    let gps_offset = blob.write_subdirectory(decoder, gps, &[]);
    let root = blob.write_table(
        &mut decoder.image_ifd(),
        Some(ROOT_TAGS),
        &[
            (Tag::ExifDirectory, exif_offset),
            (Tag::GpsDirectory, gps_offset),
        ],
    );
    if blob.over_limit {
        warnings.push("TIFF EXIF metadata partly or entirely omitted (metadata size limit)".into());
    }
    if blob.unreadable != 0 {
        warnings.push(format!(
            "TIFF EXIF metadata omitted {} unreadable values or directory pointers",
            blob.unreadable
        ));
    }
    let root = blob.u32(root?);
    blob.bytes[4..8].copy_from_slice(&root);
    Some(blob.bytes)
}

struct ExifBlob {
    order: ByteOrder,
    limit: usize,
    bytes: Vec<u8>,
    over_limit: bool,
    unreadable: usize,
}

impl ExifBlob {
    fn new(order: ByteOrder, limit: usize) -> Self {
        let header = match order {
            ByteOrder::LittleEndian => b"II\x2a\0\0\0\0\0",
            ByteOrder::BigEndian => b"MM\0\x2a\0\0\0\0",
        };
        Self {
            order,
            limit: limit.min(u32::MAX as usize),
            bytes: header.to_vec(),
            over_limit: false,
            unreadable: 0,
        }
    }

    fn u16(&self, value: u16) -> [u8; 2] {
        match self.order {
            ByteOrder::LittleEndian => value.to_le_bytes(),
            ByteOrder::BigEndian => value.to_be_bytes(),
        }
    }

    fn u32(&self, value: u32) -> [u8; 4] {
        match self.order {
            ByteOrder::LittleEndian => value.to_le_bytes(),
            ByteOrder::BigEndian => value.to_be_bytes(),
        }
    }

    fn reserve_bytes(&mut self, n: usize) -> Option<usize> {
        let start = self.bytes.len();
        let remaining = self.limit.saturating_sub(start);
        let growth = n.max(self.bytes.capacity().min(remaining));
        if n > remaining
            || (self.bytes.capacity().saturating_sub(start) < n
                && self.bytes.try_reserve_exact(growth).is_err())
        {
            self.over_limit = true;
            return None;
        }
        self.bytes.resize(start + n, 0);
        Some(start)
    }

    fn pointer(&mut self, ifd: &mut IfdDecoder<'_>, tag: Tag) -> Option<IfdPointer> {
        let entry = ifd.find_entry(tag)?;
        if entry.count() == 1
            && matches!(
                entry.field_type(),
                Type::LONG | Type::IFD | Type::LONG8 | Type::IFD8
            )
            && let Ok(Some(offset)) = ifd.find_tag_unsigned::<u64>(tag)
        {
            return (offset != 0).then_some(IfdPointer(offset));
        }
        self.unreadable += 1;
        None
    }

    fn directory<R: Read + Seek>(
        &mut self,
        decoder: &mut Decoder<R>,
        pointer: Option<IfdPointer>,
    ) -> Option<tiff::Directory> {
        match decoder.read_directory(pointer?) {
            Ok(directory) => Some(directory),
            Err(_) => {
                self.unreadable += 1;
                None
            }
        }
    }

    fn write_subdirectory<R: Read + Seek>(
        &mut self,
        decoder: &mut Decoder<R>,
        pointer: Option<IfdPointer>,
        skip: &[Tag],
    ) -> Option<u32> {
        let directory = self.directory(decoder, pointer)?;
        let mut ifd = decoder.read_directory_tags(&directory);
        let links = skip.iter().map(|&tag| (tag, None)).collect::<Vec<_>>();
        self.write_table(&mut ifd, None, &links)
    }

    fn write_table(
        &mut self,
        ifd: &mut IfdDecoder<'_>,
        only: Option<&[Tag]>,
        links: &[(Tag, Option<u32>)],
    ) -> Option<u32> {
        let mut entries = Vec::new();
        for (tag, entry) in ifd.directory().iter() {
            if only.is_none_or(|tags| tags.contains(&tag))
                && !links.iter().any(|&(link, _)| link == tag)
            {
                entries.push((tag, entry.field_type(), entry.count(), None));
            }
        }
        entries.extend(
            links.iter().filter_map(|&(tag, offset)| {
                offset.map(|offset| (tag, Type::LONG, 1, Some(offset)))
            }),
        );
        if entries.is_empty() {
            return None;
        }
        entries.sort_unstable_by_key(|&(tag, ..)| tag.to_u16());
        let table = self.reserve_bytes(2 + 12 * entries.len() + 4)?;
        let mut count = 0u16;
        for (tag, field_type, elements, pointer) in entries {
            let Some(elements) = u32::try_from(elements).ok() else {
                self.over_limit = true;
                continue;
            };
            let unit = usize::from(field_type.byte_len());
            let Some(size) = (elements as usize).checked_mul(unit) else {
                self.over_limit = true;
                continue;
            };
            let slot = table + 2 + 12 * usize::from(count);
            let mut value = [0; 4];
            if let Some(pointer) = pointer {
                value = self.u32(pointer);
            } else if size > 4 {
                let before = self.bytes.len();
                let Some(start) = self.reserve_bytes(size.saturating_add(before & 1)) else {
                    continue;
                };
                let start = start + (before & 1);
                if !matches!(ifd.find_tag_bytes(tag, &mut self.bytes[start..], 0), Ok(Some(n)) if n == size)
                {
                    self.bytes.truncate(before);
                    self.unreadable += 1;
                    continue;
                }
                value = self.u32(start as u32);
            } else if size != 0
                && !matches!(ifd.find_tag_bytes(tag, &mut value[..size], 0), Ok(Some(n)) if n == size)
            {
                self.unreadable += 1;
                continue;
            }
            let tag = self.u16(tag.to_u16());
            let field_type = self.u16(field_type.to_u16());
            let elements = self.u32(elements);
            self.bytes[slot..slot + 2].copy_from_slice(&tag);
            self.bytes[slot + 2..slot + 4].copy_from_slice(&field_type);
            self.bytes[slot + 4..slot + 8].copy_from_slice(&elements);
            self.bytes[slot + 8..slot + 12].copy_from_slice(&value);
            count += 1;
        }
        if count == 0 {
            self.bytes.truncate(table);
            return None;
        }
        let count = self.u16(count);
        self.bytes[table..table + 2].copy_from_slice(&count);
        Some(table as u32)
    }
}
