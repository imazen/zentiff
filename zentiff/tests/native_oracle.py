"""Read numeric_roundtrips outputs with tifffile and imagecodecs."""
from itertools import product
from pathlib import Path
import sys

import tifffile

root = Path(sys.argv[1])
samples = ("U8", "U16", "U32", "U64", "I8", "I16", "I32", "I64", "F16", "F32", "F64")
orders = {"Gray": 1, "GrayAlpha": 2, "Rgb": 3, "Rgba": 4, "Cmyk": 4, "Cmyka": 5}
count = 0
for sample, order, big in product(samples, orders, ("true", "false")):
    path = root / f"{sample}-{order}-{big}.tif"
    with tifffile.TiffFile(path) as tiff:
        page = tiff.pages[0]
        assert tiff.is_bigtiff == (big == "true"), path
        assert page.samplesperpixel == orders[order], path
        assert page.bitspersample == int(sample[1:]), path
        assert page.sampleformat == {"U": 1, "I": 2, "F": 3}[sample[0]], path
        assert page.photometric == {"G": 1, "R": 2, "C": 5}[order[0]], path
        alpha = order in ("GrayAlpha", "Rgba", "Cmyka")
        assert page.extrasamples == ((1,) if alpha else ()), path
        assert page.asarray().tobytes() == path.with_suffix(".raw").read_bytes(), path
        count += 1
print(f"{count} native TIFFs matched tags and sample bits")
