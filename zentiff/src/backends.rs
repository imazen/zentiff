extern crate alloc;

// Keep upstream type names and compatibility methods while the modules are private.
#[allow(
    dead_code,
    unused_imports,
    clippy::collapsible_if,
    clippy::enum_variant_names,
    clippy::upper_case_acronyms,
    clippy::wrong_self_convention
)]
#[rustfmt::skip]
#[path = "../../src/lib.rs"]
mod tiff;

#[cfg(feature = "fax")]
#[allow(
    dead_code,
    unused_imports,
    clippy::chunks_exact_to_as_chunks,
    clippy::collapsible_if,
    clippy::manual_div_ceil,
    clippy::manual_is_multiple_of,
    clippy::manual_repeat_n,
    clippy::upper_case_acronyms
)]
#[rustfmt::skip]
#[path = "../../fax/src/lib.rs"]
mod fax_backend;
