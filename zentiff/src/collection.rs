//! TIFF image collections registered through [`zencodec::CodecSet`].

use crate::tiff;
use alloc::{collections::BTreeMap, vec, vec::Vec};
use enough::Stop;
use whereat::{At, at};
use zencodec::{
    ImageFormat, ResourceLimits, SharedPulse,
    collection::{
        Cause, Collection, CollectionError, CollectionFactory, CollectionOpenContext,
        CollectionOpenError, Composition, ErasedCollection, ImageDescription, ImageId,
        ImageRequest, Origin, RegionRequest, SelectionError,
    },
    exif::ByteOrder,
    image::{ImageGeometry, ImageInterpretation, ImageOutput},
    source::DynReadAt,
};
use zenmeta::ifd::walk::{Layout, get};
use zenpixels::Orientation;

use crate::{TiffDecodeConfig, TiffError, decode::decode_selected};

const MAX_IFDS: usize = 4096;
const MAX_ENTRIES: u64 = 262_144;
const MAX_EDGES: usize = 16_384;
const MAX_DEPTH: usize = 64;
const DEFAULT_TOTAL_PIXELS: u64 = 480_000_000;

/// Register with [`zencodec::CodecSet::with_collection`] to select TIFF pages
/// and SubIFDs. Opening takes an immutable resident slice and indexes the IFDs
/// without decompressing pixels. Both Classic TIFF and BigTIFF are supported.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default)]
pub struct TiffCollectionFactory {
    native_samples: bool,
}

impl TiffCollectionFactory {
    /// Create a TIFF collection factory.
    pub const fn new() -> Self {
        Self {
            native_samples: false,
        }
    }

    /// Apply [`TiffDecodeConfig::with_native_samples`] to each selected page.
    #[must_use]
    pub const fn with_native_samples(mut self, native: bool) -> Self {
        self.native_samples = native;
        self
    }
}

impl CollectionFactory for TiffCollectionFactory {
    fn formats(&self) -> &[ImageFormat] {
        &[ImageFormat::Tiff]
    }

    fn open_with<'a>(
        &self,
        source: &'a mut dyn DynReadAt,
        context: CollectionOpenContext,
    ) -> Result<ErasedCollection<'a>, Cause> {
        if context.view != Composition::Composited {
            return Err(SelectionError::UnsupportedComposition.into());
        }
        if context.output_storage.is_some() {
            return Err(CollectionOpenError::UnsupportedOutputStorage.into());
        }
        if let Some(policy) = context
            .policy
            .filter(|p| *p != zencodec::decode::DecodePolicy::none())
        {
            return Err(CollectionOpenError::UnsupportedDecodePolicy {
                unsupported: policy,
            }
            .into());
        }
        let limits = context.limits.unwrap_or_default();
        let mut unsupported = limits;
        unsupported.max_pixels = None;
        unsupported.max_memory_bytes = None;
        unsupported.max_input_bytes = None;
        unsupported.max_output_bytes = None;
        unsupported.max_width = None;
        unsupported.max_height = None;
        unsupported.max_total_pixels = None;
        unsupported.threading = ResourceLimits::default().threading;
        if unsupported != ResourceLimits::default() {
            return Err(CollectionOpenError::UnsupportedLimits { unsupported }.into());
        }

        let pulse = context.pulse;
        pulse.check().map_err(at_stop)?;
        let data = DynReadAt::as_slice(source).ok_or(CollectionOpenError::ResidentInputRequired)?;
        limits
            .check_input_size(data.len() as u64)
            .map_err(At::wrap)?;
        let config = TiffDecodeConfig {
            max_pixels: limits
                .max_pixels
                .or(Some(TiffDecodeConfig::DEFAULT_MAX_PIXELS)),
            max_width: limits.max_width,
            max_height: limits.max_height,
            native_samples: self.native_samples,
            max_memory_bytes: limits
                .max_memory_bytes
                .or(Some(TiffDecodeConfig::DEFAULT_MAX_MEMORY)),
            ..TiffDecodeConfig::default()
        };
        let layout = header(data).ok_or_else(invalid_ifd)?;
        let first = layout
            .offset(data, layout.inline_cap())
            .ok_or_else(invalid_ifd)?;
        let graph = Graph::read(data, layout, first, &config, limits, &pulse)?;
        pulse.check().map_err(at_stop)?;
        Ok(ErasedCollection::new(TiffCollection {
            data,
            layout,
            graph,
            config,
            pulse,
            origin: Origin::new(),
        }))
    }
}

#[derive(Default)]
struct Directory {
    size: (u32, u32),
    orientation: Option<Orientation>,
    flags: u32,
    next: u64,
    sub: Vec<u64>,
    // Cached longest SubIFD path. None means still on the DFS stack.
    depth: Option<usize>,
}

struct Graph {
    nodes: BTreeMap<u64, Directory>,
    roots: Vec<u64>,
}

impl Graph {
    fn read(
        data: &[u8],
        layout: Layout,
        first: u64,
        config: &TiffDecodeConfig,
        limits: ResourceLimits,
        pulse: &SharedPulse,
    ) -> Result<Self, Cause> {
        let mut nodes = BTreeMap::<u64, Directory>::new();
        let mut pending = vec![(first, false)];
        let (mut entries, mut edges, mut total_pixels) = (0u64, 0usize, 0u64);
        let max_total = limits.max_total_pixels.unwrap_or(DEFAULT_TOTAL_PIXELS);
        while let Some((offset, finish)) = pending.pop() {
            pulse.check().map_err(at_stop)?;
            if offset == 0 {
                continue;
            }
            if finish {
                let node = &nodes[&offset];
                let next_depth = nodes
                    .get(&node.next)
                    .and_then(|n| n.depth)
                    .unwrap_or_default();
                let sub_depth = node
                    .sub
                    .iter()
                    .map(|child| nodes[child].depth.unwrap_or_default() + 1)
                    .max()
                    .unwrap_or_default();
                let depth = next_depth.max(sub_depth);
                if depth > MAX_DEPTH {
                    return Err(SelectionError::DiscoveryLimit.into());
                }
                nodes.get_mut(&offset).unwrap().depth = Some(depth);
                continue;
            }
            if let Some(node) = nodes.get(&offset) {
                if node.depth.is_none() {
                    return Err(SelectionError::Cycle.into());
                }
                continue;
            }
            if nodes.len() == MAX_IFDS {
                return Err(SelectionError::DiscoveryLimit.into());
            }
            let node = read_directory(data, layout, offset, &mut entries, &mut edges, pulse)?;
            let (width, height) = node.size;
            config.validate(width, height, 0, 0)?;
            total_pixels = total_pixels
                .checked_add(u64::from(width) * u64::from(height))
                .ok_or(SelectionError::DiscoveryLimit)?;
            if total_pixels > max_total {
                return Err(At::wrap(zencodec::LimitExceeded::TotalPixels {
                    actual: total_pixels,
                    max: max_total,
                })
                .into());
            }
            pending.push((offset, true));
            pending.push((node.next, false));
            pending.extend(node.sub.iter().copied().map(|child| (child, false)));
            nodes.insert(offset, node);
        }

        let mut roots = Vec::new();
        let mut offset = first;
        while let Some(node) = nodes.get(&offset) {
            if node.flags & 5 == 0 {
                roots.push(offset);
            }
            offset = node.next;
        }
        Ok(Self { nodes, roots })
    }
}

fn header(data: &[u8]) -> Option<Layout> {
    let order = match data.get(..2)? {
        b"II" => ByteOrder::Little,
        b"MM" => ByteOrder::Big,
        _ => return None,
    };
    let little = Layout::new(order, false);
    match little.u16(data, 2)? {
        42 => Some(little),
        43 if little.u16(data, 4)? == 8 && little.u16(data, 6)? == 0 => {
            Some(Layout::new(order, true))
        }
        _ => None,
    }
}

fn read_directory(
    data: &[u8],
    layout: Layout,
    offset: u64,
    entries: &mut u64,
    edges: &mut usize,
    pulse: &SharedPulse,
) -> Result<Directory, Cause> {
    let bad = invalid_ifd;
    // A valid directory starts after the header and has a full entry table
    // and next pointer. Check all arithmetic before splitting the table.
    let count = if layout.count_len() == 8 {
        layout.u64(data, offset)
    } else {
        layout.u16(data, offset).map(u64::from)
    }
    .filter(|_| offset >= layout.header_len())
    .ok_or_else(bad)?;
    if count > MAX_ENTRIES - *entries {
        return Err(SelectionError::DiscoveryLimit.into());
    }
    *entries += count;
    let table = offset + layout.count_len();
    let end = table + count * layout.entry_len();
    let mut node = Directory {
        next: layout.offset(data, end).ok_or_else(bad)?,
        ..Directory::default()
    };
    let mut new_flags = None;
    let mut old_flags = 0;
    for i in 0..count {
        pulse.check().map_err(at_stop)?;
        let entry = table + i * layout.entry_len();
        let tag = layout.u16(data, entry).ok_or_else(bad)?;
        if !matches!(tag, 254 | 255 | 256 | 257 | 274 | 330) {
            continue;
        }
        let field_type = layout.u16(data, entry + 2).ok_or_else(bad)?;
        let len = layout.offset(data, entry + 4).ok_or_else(bad)?;
        let field = entry + 4 + layout.inline_cap();
        let size = match field_type {
            3 => 2,
            4 | 13 => 4,
            16 | 18 => 8,
            _ => return Err(bad().into()),
        };
        let bytes = len.checked_mul(size).ok_or_else(bad)?;
        let value = if bytes <= layout.inline_cap() {
            field
        } else {
            layout.offset(data, field).ok_or_else(bad)?
        };
        get(data, value, bytes).ok_or_else(bad)?;
        let read = |at| {
            match size {
                2 => layout.u16(data, at).map(u64::from),
                4 => layout.u32(data, at).map(u64::from),
                _ => layout.u64(data, at),
            }
            .ok_or_else(bad)
        };
        if tag == 330 {
            if len > (MAX_EDGES - *edges) as u64 {
                return Err(SelectionError::DiscoveryLimit.into());
            }
            *edges += len as usize;
            node.sub.clear();
            for i in 0..len {
                pulse.check().map_err(at_stop)?;
                let child = read(value + i * size)?;
                if child != 0 {
                    node.sub.push(child);
                }
            }
            continue;
        }
        if len != 1 {
            return Err(bad().into());
        }
        let value = u32::try_from(read(value)?).map_err(|_| bad())?;
        match tag {
            254 => new_flags = Some(value),
            255 => old_flags = u32::from(value == 2),
            256 => node.size.0 = value,
            257 => node.size.1 = value,
            274 => {
                node.orientation = Some(
                    u8::try_from(value)
                        .ok()
                        .and_then(Orientation::from_exif)
                        .ok_or_else(bad)?,
                )
            }
            _ => unreachable!(),
        }
    }
    if node.size.0 == 0 || node.size.1 == 0 {
        return Err(bad().into());
    }
    node.flags = new_flags.unwrap_or(old_flags);
    Ok(node)
}

fn invalid_ifd() -> At<TiffError> {
    at!(TiffError::InvalidInput(
        "invalid TIFF image directory".into()
    ))
}

fn at_stop(reason: enough::StopReason) -> At<TiffError> {
    at!(TiffError::from(reason))
}

type Selection<T> = Result<T, At<CollectionError>>;

struct TiffCollection<'a> {
    data: &'a [u8],
    layout: Layout,
    graph: Graph,
    config: TiffDecodeConfig,
    pulse: SharedPulse,
    origin: Origin,
}

impl TiffCollection<'_> {
    fn check(&self) -> Selection<()> {
        self.pulse
            .check()
            .map_err(|reason| CollectionError::located(at_stop(reason).into()))
    }

    fn key(&self, id: &ImageId) -> Selection<u64> {
        self.check()?;
        self.origin
            .key(id)
            .map_err(|err| CollectionError::located(err.into()))
    }
}

impl Collection for TiffCollection<'_> {
    type Cursor = alloc::vec::IntoIter<u64>;

    fn view(&self) -> Composition {
        Composition::Composited
    }

    fn images(&mut self) -> Selection<Self::Cursor> {
        self.check()?;
        Ok(self.graph.roots.clone().into_iter())
    }

    fn children(&mut self, image: &ImageId) -> Selection<Self::Cursor> {
        let key = self.key(image)?;
        let mut children = Vec::new();
        let mut seen = alloc::collections::BTreeSet::new();
        for &start in &self.graph.nodes[&key].sub {
            let mut child = start;
            while child != 0 && seen.insert(child) {
                self.check()?;
                children.push(child);
                child = self.graph.nodes[&child].next;
            }
        }
        self.check()?;
        Ok(children.into_iter())
    }

    fn next(&mut self, cursor: &mut Self::Cursor) -> Selection<Option<ImageId>> {
        self.check()?;
        Ok(cursor.next().map(|key| self.origin.image(key)))
    }

    fn describe(&mut self, image: &ImageId) -> Selection<ImageDescription> {
        let key = self.key(image)?;
        let node = &self.graph.nodes[&key];
        let desc =
            ImageDescription::new(node.size).with_orientation(node.orientation.unwrap_or_default());
        desc.validate()?;
        Ok(desc)
    }

    fn decode(&mut self, image: &ImageId, request: &ImageRequest) -> Selection<ImageOutput> {
        let key = self.key(image)?;
        let node = &self.graph.nodes[&key];
        let (width, height) = node.size;
        let region = request
            .region
            .resolve(width, height)
            .map_err(|err| CollectionError::located(err.into()))?;
        if !matches!(request.region, RegionRequest::Full) {
            return Err(CollectionError::located(
                SelectionError::UnsupportedRegion.into(),
            ));
        }
        let bytes = if self.layout.is_little_endian() {
            key.to_le_bytes()
        } else {
            key.to_be_bytes()
        };
        let field = match (self.layout.inline_cap(), self.layout.is_little_endian()) {
            (4, true) => &bytes[..4],
            (4, false) => &bytes[4..],
            _ => &bytes[..],
        };
        let output = decode_selected(self.data, &self.config, &self.pulse, Some(field))
            .map_err(|err| CollectionError::located(err.into()))?;
        let geometry = ImageGeometry {
            canvas_width: width,
            canvas_height: height,
            region,
        };
        let mut interpretation =
            ImageInterpretation::packed(geometry, node.orientation.unwrap_or_default());
        interpretation.composition = Some(Composition::Composited);
        interpretation
            .source_details
            .insert(crate::codec::tiff_info_to_image_info(&output.info).metadata());
        interpretation.source_details.insert(output.info);
        let image = ImageOutput::packed(output.pixels, Vec::new(), interpretation)
            .map_err(|err| CollectionError::located(err.into()))?;
        self.check()?;
        Ok(image)
    }
}

/// Write selected packed images in iteration order as one TIFF. Each item is
/// decoded or supplied on demand. A failed item aborts the entire output.
/// Page orientation and any attached `zencodec::Metadata` travel with the page.
pub fn encode_pages(
    pages: impl IntoIterator<Item = Result<ImageOutput, Cause>>,
    config: &crate::TiffEncodeConfig,
    stop: &dyn Stop,
) -> Result<Vec<u8>, Cause> {
    let mut pages = pages.into_iter().peekable();
    stop.check().map_err(at_stop)?;
    if pages.peek().is_none() {
        return Err(at!(TiffError::InvalidInput(
            "TIFF requires at least one page".into()
        ))
        .into());
    }
    let mut buf = std::io::Cursor::new(Vec::new());
    if config.big_tiff {
        let encoder = tiff::encoder::TiffEncoder::new_big(&mut buf).map_err(tiff_error)?;
        write_pages(encoder, pages, config, stop)?;
    } else {
        let encoder = tiff::encoder::TiffEncoder::new(&mut buf).map_err(tiff_error)?;
        write_pages(encoder, pages, config, stop)?;
    }
    stop.check().map_err(at_stop)?;
    Ok(buf.into_inner())
}

fn write_pages<K: tiff::encoder::TiffKind>(
    mut encoder: tiff::encoder::TiffEncoder<&mut std::io::Cursor<Vec<u8>>, K>,
    pages: impl Iterator<Item = Result<ImageOutput, Cause>>,
    config: &crate::TiffEncodeConfig,
    stop: &dyn Stop,
) -> Result<(), Cause> {
    encoder = encoder.with_compression(config.compression.to_tiff()?);
    for page in pages {
        stop.check().map_err(at_stop)?;
        let page = page?;
        let facts = page.interpretation();
        let mut metadata = facts
            .source_details
            .get::<zencodec::Metadata>()
            .cloned()
            .unwrap_or_default();
        // Source metadata can predate a rotation baked into this page.
        metadata.orientation = facts.orientation.unwrap_or_default();
        encoder = page.with_pixels(|view| {
            let mut encoder = encoder.with_predictor(config.effective_predictor(view.format()));
            let format = view.format();
            if !format.layout().packing().is_full() {
                return Err(at!(TiffError::UnsupportedFeature(
                    "TIFF page requires full-width samples".into()
                ))
                .into());
            }
            let meta = crate::codec::lower_metadata(
                Some(&metadata),
                &zencodec::encode::EncodePolicy::none(),
                &view,
            )?;
            let data = crate::encode::encode_bytes(&view, stop)?;
            stop.check().map_err(at_stop)?;
            crate::encode::write_image_with_meta(
                &mut encoder,
                view.width(),
                view.height(),
                format,
                &data,
                &meta,
            )?;
            Ok::<_, Cause>(encoder)
        })??;
    }
    Ok(())
}

fn tiff_error(error: tiff::TiffError) -> At<TiffError> {
    at!(TiffError::from_tiff(error))
}
