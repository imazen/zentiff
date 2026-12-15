#![no_main]

use libfuzzer_sys::fuzz_target;
use std::collections::HashSet;
use zencodec::{
    ImageFormat, ResourceLimits, SharedPulse,
    collection::{Collection, CollectionFactory, CollectionOpenContext, Composition},
    source::{ReadAtShim, SliceReadAt},
};
use zentiff::collection::TiffCollectionFactory;

fuzz_target!(|data: &[u8]| {
    let mut source = ReadAtShim(SliceReadAt::new(data));
    let mut context = CollectionOpenContext::new(
        ImageFormat::Tiff,
        Composition::Composited,
        SharedPulse::default(),
    );
    context.limits = Some(
        ResourceLimits::default()
            .with_max_input_bytes(1 << 20)
            .with_max_total_pixels(1 << 24),
    );
    let Ok(mut images) = TiffCollectionFactory::new().open_with(&mut source, context) else {
        return;
    };

    let mut pending = vec![images.images().unwrap()];
    let mut seen = HashSet::new();
    for _ in 0..4096 {
        let Some(cursor) = pending.last_mut() else {
            break;
        };
        let Some(id) = images.next(cursor).unwrap() else {
            pending.pop();
            continue;
        };
        images.describe(&id).unwrap();
        if seen.insert(id.clone()) {
            pending.push(images.children(&id).unwrap());
        }
    }
});
