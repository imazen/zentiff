//! Wrapper tests that build fixtures with the same private backend.

include!("../src/backends.rs");

#[path = "corpus_decode.rs"]
mod corpus_decode;
#[path = "extra_samples.rs"]
mod extra_samples;
#[path = "inventory.rs"]
mod inventory;
#[path = "metadata.rs"]
mod metadata;
#[path = "operating_points.rs"]
mod operating_points;
#[path = "orientation.rs"]
mod orientation;
#[path = "pulse.rs"]
mod pulse;
#[path = "zencodec_integration.rs"]
mod zencodec_integration;
