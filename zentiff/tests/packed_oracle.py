"""Check ZENTIFF_PACKED_ORACLE_DIR from native_packed_samples_roundtrip_at_declared_depth."""
from itertools import product
from pathlib import Path
import re
import subprocess
import sys

import tifffile

root = Path(sys.argv[1])
orders = ("Gray", "GrayAlpha", "Rgb", "Rgba", "Cmyk", "Cmyka")
methods = ("Uncompressed", "Lzw", "Deflate", "PackBits")
depths = [n for n in range(1, 32) if n not in (8, 16)]
count = triples = 0
for order, bits, method in product(orders, depths, methods):
    path = root / f"{order}-{bits}-{method}.tif"
    expected = path.with_suffix(".raw").read_bytes()
    with tifffile.TiffFile(path) as tif:
        page = tif.pages[0]
        assert page.bitspersample == bits, path
        assert page.extrasamples == {"GrayAlpha": (2,), "Rgba": (2,), "Cmyka": (1,)}.get(order, ()), path
        assert page.predictor == 1, path
        assert tif.is_bigtiff == (method == "Lzw"), path
        if bits == 24:
            # LibTIFF reads 24-bit triples in file byte order. Some unpackers
            # treat them as an MSB-first stream even in little-endian files.
            dump = subprocess.check_output(["tiffinfo", "-d", path], text=True)
            rows = re.findall(r"^(?: [0-9a-fA-F]{2})+$", dump, re.MULTILINE)
            actual = bytes.fromhex("".join(rows))
            start = int(sys.byteorder == "big")
            wanted = b"".join(expected[i + start:i + start + 3] for i in range(0, len(expected), 4))
            assert actual == wanted, path
            triples += 1
        else:
            assert page.asarray().tobytes() == expected, path
            count += 1
print(f"{count} packed TIFFs matched tifffile and {triples} 24-bit TIFFs matched libtiff")
