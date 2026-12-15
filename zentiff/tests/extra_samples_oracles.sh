#!/usr/bin/env bash
set -euo pipefail

command -v "${TIFFINFO:-tiffinfo}" >/dev/null
command -v "${TIFFCP:-tiffcp}" >/dev/null
if [[ -z ${MAGICK:-} ]]; then
    if command -v magick >/dev/null; then
        MAGICK=magick
    else
        MAGICK=convert
    fi
fi
command -v "$MAGICK" >/dev/null

# One test generates the native and metadata-bearing TIFFs and their expected RGBA.
output=${ZENTIFF_ALPHA_ORACLE_DIR:?set a writable directory for the TIFF oracle outputs}
mkdir -p "$output"
cargo test --locked -p zentiff --features zencodec --test backend extra_samples::

for layout in rgba-straight rgba-associated rgba-opaque graya-straight graya-associated; do
    for suffix in "" "-metadata"; do
        stem="$output/$layout$suffix"
        "${TIFFINFO:-tiffinfo}" -D "$stem.tif" > "$stem.info" 2> "$stem.stderr"
        test ! -s "$stem.stderr"
        "${TIFFCP:-tiffcp}" -c none "$stem.tif" "$stem.copy.tif"
        for input in "$stem.tif" "$stem.copy.tif"; do
            "$MAGICK" -regard-warnings "$input" -depth 8 "rgba:$stem.actual"
            cmp "$stem.rgba" "$stem.actual"
        done
        printf 'Exact libtiff and ImageMagick readback for %s%s\n' "$layout" "$suffix"
    done
done
