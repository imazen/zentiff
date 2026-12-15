#!/usr/bin/env bash
set -euo pipefail

source_dir="$1"
oracle_dir="$2"
jobs="${3:-2}"
mkdir -p "$source_dir" "$oracle_dir"
source_dir="$(cd "$source_dir" && pwd)"
oracle_dir="$(cd "$oracle_dir" && pwd)"
cd "$source_dir"

download() {
  local url="$1" archive="$2" digest="$3"
  curl --fail --silent --show-error --location --retry 3 --max-time 60 \
    --output "$archive" "$url"
  printf '%s  %s\n' "$digest" "$archive" | sha256sum --check
}

# Keep the FFmpeg and libvpx revisions of the previous prebuilt oracle.
vpx_rev=888bafc78d8bddb5cfc4262c93f456c812763571
download "https://codeload.github.com/webmproject/libvpx/tar.gz/$vpx_rev" libvpx.tar.gz \
  8090bca64dd83add5165f2e63ac0680805cc3a619d6cb5b2217991dc6395238d
download https://ffmpeg.org/releases/ffmpeg-7.0.2.tar.xz ffmpeg.tar.xz \
  8646515b638a3ad303e23af6a3587734447cb8fc0a0c064ecdb8e95c4fd8b389

tar -xzf libvpx.tar.gz
tar -xJf ffmpeg.tar.xz
(
  cd "libvpx-$vpx_rev"
  ./configure --target=x86-linux-gcc --as=nasm --prefix="$source_dir/vpx" \
    --disable-examples --disable-tools --disable-docs --disable-unit-tests \
    --disable-webm-io --disable-libyuv
  make -j"$jobs" install
)
(
  cd ffmpeg-7.0.2
  PKG_CONFIG_PATH="$source_dir/vpx/lib/pkgconfig" ./configure \
    --arch=x86 --cc='gcc -m32' --extra-ldflags=-static --pkg-config-flags=--static \
    --disable-autodetect --disable-everything --disable-debug --disable-doc \
    --disable-network --disable-ffprobe --enable-libvpx \
    --enable-decoder=jpeg2000,tiff,vp8,vp9,wrapped_avframe \
    --enable-encoder=libvpx_vp8,libvpx_vp9,rawvideo,wrapped_avframe \
    --enable-parser=jpeg2000,vp8,vp9 \
    --enable-demuxer=image2,image_j2k_pipe,ivf,matroska,tiff_pipe --enable-muxer=ivf,null,rawvideo \
    --enable-indev=lavfi --enable-filter=color,format,scale,testsrc2 \
    --enable-protocol=file,pipe
  make -j"$jobs" ffmpeg
  install -m 755 ffmpeg "$oracle_dir/ffmpeg"
)
