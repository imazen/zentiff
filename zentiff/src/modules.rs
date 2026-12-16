extern crate std;

include!("backends.rs");

// Crate info for whereat error tracing
whereat::define_at_crate_info!();

/// Allocation helpers honoring a per-site fallibility preference (the
/// crate-local mirror of `zencodec::resources::AllocPreference`).
mod alloc_util;
#[cfg(feature = "zencodec")]
pub mod codec;
#[cfg(feature = "collections")]
pub mod collection;
mod decode;
mod encode;
mod error;
#[cfg(feature = "fax")]
mod fax;
#[cfg(feature = "inventory")]
mod inventory;
#[cfg(feature = "zenjpeg")]
mod jpeg;

/// Sweep-plan construction over the encoder knob space (variant-
/// generation playbook; see `zenjpeg/docs/VARIANT_GENERATION.md`).
/// The entire curated space is trial-class (lossless).
pub mod sweep;

//#[cfg(feature = "zennode")]
//pub mod zennode_defs;

#[cfg(feature = "collections")]
pub use decode::region::decode_region;
pub use decode::{TiffColorType, TiffDecodeConfig, TiffDecodeOutput, TiffInfo, decode, probe};
/// Cross-codec uniformity bundle (`__expert`-gated). Mirrors `zenjpeg`'s
/// `InternalParams` so external pipelines (calibration sweeps, picker
/// training) can drive every codec the same way. See
/// [`internal_params::InternalParams`] and
/// [`TiffEncodeConfig::with_internal_params`].
#[cfg(feature = "__expert")]
pub use encode::internal_params;
#[cfg(feature = "__expert")]
pub use encode::internal_params::InternalParams;
pub use encode::{Compression, Predictor, TiffEncodeConfig, encode, encode_into};
pub use error::TiffError;

/// Result type alias for zentiff operations.
pub type Result<T> = core::result::Result<T, whereat::At<TiffError>>;
