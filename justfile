default:
    @just --list

# Format code + regenerate the public-API surface snapshot.
# The snapshot runner lives in the standalone apidoc/ package, so it is
# never built or run by plain `cargo test` or any CI job.
fmt:
    cargo fmt --all
    rustfmt --edition 2024 zentiff/src/{modules,backends}.rs
    cargo test --manifest-path apidoc/Cargo.toml

# Regenerate the public-API surface snapshot only
api-doc:
    cargo test --manifest-path apidoc/Cargo.toml

# Verify the committed snapshot is current
api-doc-check:
    ZEN_API_DOC=check cargo test --manifest-path apidoc/Cargo.toml

# Run all tests
test:
    cargo test

# Run clippy over all targets and features
clippy:
    cargo clippy --all-features --all-targets -- -D warnings

# Decode TIFFs with libtiff 4.7.2 (built into ~/.cache by parity/build-libtiff.sh) and with
# image-tiff, and compare the samples: `just parity ~/tmp/parity/run tests/images ...`.
parity out +inputs:
    parity/run.sh {{out}} {{inputs}}

# Fetch the upstream default branch and compute the merge without changing HEAD.
sync-upstream:
    git fetch https://github.com/image-rs/image-tiff.git refs/heads/main
    git merge-tree --write-tree HEAD FETCH_HEAD

# Build every standalone fuzz harness.
fuzz-build:
    cargo +nightly fuzz build --fuzz-dir zentiff/fuzz --all-features
