#![cfg(feature = "collections")]

use zencodec::{
    CodecSet, ImageFormat, ResourceLimits, SharedPulse,
    collection::{
        CollectionFactory, CollectionOpenContext, Composition, ImageRequest, OpenRequest,
        SelectionError,
    },
    decode::{DecodeJob, DecoderConfig},
    operation::PolicySet,
    source::{ReadAtShim, SliceReadAt},
};
use zentiff::{codec::TiffDecoderCodecConfig, collection::TiffCollectionFactory};

const SLOT: usize = 192;

#[derive(Clone, Copy, Default)]
struct Ifd {
    next: u32,
    sub: u32,
    flags: u32,
    sample: u8,
}

fn file(ifds: &[Ifd]) -> Vec<u8> {
    let mut data = vec![0; (ifds.len() + 1) * SLOT];
    data[..8].copy_from_slice(&[b'I', b'I', 42, 0, SLOT as u8, 0, 0, 0]);
    for (i, node) in ifds.iter().enumerate() {
        let at = (i + 1) * SLOT;
        let mut tags = vec![
            (254u16, 4u16, node.flags),
            (256, 4, 2),
            (257, 4, 1),
            (258, 3, 8),
            (259, 3, 1),
            (262, 3, 1),
            (273, 4, (at + SLOT - 2) as u32),
            (278, 4, 1),
            (279, 4, 2),
        ];
        if node.sub != 0 {
            tags.push((330, 13, node.sub * SLOT as u32));
        }
        if i == 0 && ifds.len() == 4 {
            // EXIF version and GPS version IFDs live outside the image graph.
            data[32..50].copy_from_slice(&[
                1, 0, 0, 144, 7, 0, 4, 0, 0, 0, b'0', b'2', b'3', b'2', 0, 0, 0, 0,
            ]);
            data[64..82].copy_from_slice(&[1, 0, 0, 0, 1, 0, 4, 0, 0, 0, 2, 3, 0, 0, 0, 0, 0, 0]);
            tags.extend([(34665, 13, 32), (34853, 13, 64)]);
        }
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(tags.len() as u16).to_le_bytes());
        for (tag, field, value) in tags {
            bytes.extend_from_slice(&tag.to_le_bytes());
            bytes.extend_from_slice(&field.to_le_bytes());
            bytes.extend_from_slice(&1u32.to_le_bytes());
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(&(node.next * SLOT as u32).to_le_bytes());
        data[at..at + bytes.len()].copy_from_slice(&bytes);
        data[at + SLOT - 2..at + SLOT].fill(node.sample);
    }
    data
}

#[test]
fn independent_pages_shared_subifd_and_reduced_supplements() {
    let data = file(&[
        Ifd {
            next: 2,
            sub: 4,
            sample: 27,
            ..Ifd::default()
        },
        Ifd {
            next: 3,
            sub: 4,
            sample: 61,
            ..Ifd::default()
        },
        Ifd {
            flags: 1,
            sample: 97,
            ..Ifd::default()
        },
        Ifd {
            flags: 1,
            sample: 133,
            ..Ifd::default()
        },
    ]);
    if let Some(dir) = std::env::var_os("ZENTIFF_COLLECTION_ORACLE_DIR") {
        std::fs::write(std::path::Path::new(&dir).join("pages.tif"), &data).unwrap();
    }
    let info = TiffDecoderCodecConfig::new().job().probe(&data).unwrap();
    assert_eq!(info.sequence.count(), Some(2));
    assert!(info.supplements.pyramid);

    let codecs = CodecSet::new().with_collection(TiffCollectionFactory::new());
    let mut source = ReadAtShim(SliceReadAt::new(&data));
    let mut items = codecs
        .open_collection(
            ImageFormat::Tiff,
            &mut source,
            OpenRequest::new(Composition::Composited, 32),
            PolicySet::new(),
            SharedPulse::default(),
        )
        .unwrap();
    let mut images = items.images().unwrap();
    let first = items.next(&mut images).unwrap().unwrap();
    let second = items.next(&mut images).unwrap().unwrap();
    assert!(items.next(&mut images).unwrap().is_none());

    let mut children = items.children(&first).unwrap();
    let thumbnail = items.next(&mut children).unwrap().unwrap();
    assert!(items.next(&mut children).unwrap().is_none());
    let mut children = items.children(&second).unwrap();
    assert_eq!(items.next(&mut children).unwrap(), Some(thumbnail.clone()));
    assert!(items.next(&mut children).unwrap().is_none());

    for (id, value) in [(&first, 27), (&second, 61), (&thumbnail, 133)] {
        assert_eq!(items.describe(id).unwrap().stored_size, (2, 1));
        let image = items.decode(id, &ImageRequest::new()).unwrap();
        image
            .with_pixels(|pixels| {
                assert_eq!(pixels.row(0), &[value, value]);
                if let Some(dir) = std::env::var_os("ZENTIFF_COLLECTION_ORACLE_DIR") {
                    std::fs::write(
                        std::path::Path::new(&dir).join(format!("page-{value}.zentiff")),
                        pixels.row(0),
                    )
                    .unwrap();
                }
            })
            .unwrap();
    }

    let selected = [second, first.clone()];
    let bytes = zentiff::collection::encode_pages(
        selected.iter().map(|id| {
            items
                .decode(id, &ImageRequest::new())
                .map(|outcome| outcome.into_output())
                .map_err(Into::into)
        }),
        &zentiff::TiffEncodeConfig::default(),
        &enough::Unstoppable,
    )
    .unwrap();
    if let Some(dir) = std::env::var_os("ZENTIFF_COLLECTION_ORACLE_DIR") {
        std::fs::write(std::path::Path::new(&dir).join("reordered.tif"), &bytes).unwrap();
    }
    let mut output = ReadAtShim(SliceReadAt::new(&bytes));
    let mut output = codecs
        .open_collection(
            ImageFormat::Tiff,
            &mut output,
            OpenRequest::new(Composition::Composited, 16),
            PolicySet::new(),
            SharedPulse::default(),
        )
        .unwrap();
    let mut cursor = output.images().unwrap();
    for value in [61, 27] {
        let id = output.next(&mut cursor).unwrap().unwrap();
        output
            .decode(&id, &ImageRequest::new())
            .unwrap()
            .with_pixels(|pixels| {
                assert_eq!(pixels.row(0), &[value, value]);
            })
            .unwrap();
    }
    assert!(output.next(&mut cursor).unwrap().is_none());

    let mut other_source = ReadAtShim(SliceReadAt::new(&data));
    let mut other = codecs
        .open_collection(
            ImageFormat::Tiff,
            &mut other_source,
            OpenRequest::new(Composition::Composited, 32),
            PolicySet::new(),
            SharedPulse::default(),
        )
        .unwrap();
    let err = other.describe(&first).unwrap_err();
    assert!(matches!(
        zencodec::find_cause::<SelectionError>(&err),
        Some(SelectionError::ForeignImage)
    ));
    let err = other.next(&mut images).unwrap_err();
    assert!(matches!(
        zencodec::find_cause::<SelectionError>(&err),
        Some(SelectionError::ForeignCursor)
    ));
}

fn context() -> CollectionOpenContext {
    CollectionOpenContext::new(
        ImageFormat::Tiff,
        Composition::Composited,
        SharedPulse::default(),
    )
}

fn reject(data: &[u8], context: CollectionOpenContext) -> zencodec::collection::Cause {
    let mut source = ReadAtShim(SliceReadAt::new(data));
    TiffCollectionFactory::new()
        .open_with(&mut source, context)
        .err()
        .expect("expected refusal")
}

#[test]
fn cycles_and_excessive_nesting_refused_at_open() {
    for graph in [
        vec![Ifd {
            next: 1,
            ..Ifd::default()
        }],
        vec![Ifd {
            sub: 1,
            ..Ifd::default()
        }],
        vec![
            Ifd {
                sub: 2,
                ..Ifd::default()
            },
            Ifd {
                next: 1,
                ..Ifd::default()
            },
        ],
    ] {
        assert_eq!(
            zencodec::find_cause::<SelectionError>(reject(&file(&graph), context()).as_ref()),
            Some(&SelectionError::Cycle)
        );
    }
    let graph: Vec<_> = (2..=67)
        .map(|sub| Ifd {
            sub,
            ..Ifd::default()
        })
        .chain([Ifd::default()])
        .collect();
    assert_eq!(
        zencodec::find_cause::<SelectionError>(reject(&file(&graph), context()).as_ref()),
        Some(&SelectionError::DiscoveryLimit)
    );
}

#[test]
fn aggregate_pixels_count_each_shared_image_once() {
    let data = file(&[
        Ifd {
            next: 2,
            sub: 3,
            ..Ifd::default()
        },
        Ifd {
            sub: 3,
            ..Ifd::default()
        },
        Ifd::default(),
    ]);
    let limits = ResourceLimits::default()
        .with_max_pixels(2)
        .with_max_total_pixels(6);
    let mut ctx = context();
    ctx.limits = Some(limits);
    let mut src = ReadAtShim(SliceReadAt::new(&data));
    assert!(
        TiffCollectionFactory::new()
            .open_with(&mut src, ctx.clone())
            .is_ok()
    );
    ctx.limits = Some(limits.with_max_total_pixels(5));
    let err = reject(&data, ctx);
    assert!(matches!(
        zencodec::find_cause::<zencodec::LimitExceeded>(err.as_ref()),
        Some(zencodec::LimitExceeded::TotalPixels { actual: 6, max: 5 })
    ));
}

#[test]
#[cfg(feature = "fax")]
fn selects_a_big_endian_bigtiff() {
    use zencodec::collection::Collection;
    let fixture: Vec<_> = include_str!("fax/g4-tiled-bigtiff.hex")
        .split_ascii_whitespace()
        .flat_map(|line| line.as_bytes().as_chunks::<2>().0)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect();
    let mut source = ReadAtShim(SliceReadAt::new(&fixture));
    let mut collection = TiffCollectionFactory::new()
        .open_with(&mut source, context())
        .unwrap();
    let mut cursor = collection.images().unwrap();
    let id = collection.next(&mut cursor).unwrap().unwrap();
    let description = collection.describe(&id).unwrap();
    assert_eq!(description.stored_size, (19, 35));
    let output = collection.decode(&id, &ImageRequest::new()).unwrap();
    output
        .with_pixels(|pixels| {
            assert_eq!(
                pixels.row(0),
                &[
                    255, 255, 255, 255, 0, 0, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0, 0, 255
                ]
            );
        })
        .unwrap();
}
