#!/usr/bin/env python3

import hashlib
from pathlib import Path
import struct
import sys


root = Path(__file__).resolve().parent.parent
corpus = Path(sys.argv[1]) if len(sys.argv) > 1 else root / "fuzz" / "corpus"
assets = root / "crates" / "soundlog" / "assets"

mdx = (assets / "mdx" / "mdx_pcm_reference.mdx").read_bytes()
pdx = (assets / "mdx" / "mdx_fm_loop.pdx").read_bytes()
vgm = (assets / "vgm" / "ym2151_a4.vgm").read_bytes()

s98 = bytearray(0x30)
s98[:4] = b"S983"
struct.pack_into("<I", s98, 4, 1)
struct.pack_into("<I", s98, 0x14, 0x30)
struct.pack_into("<I", s98, 0x18, 0x33)
struct.pack_into("<I", s98, 0x1C, 1)
struct.pack_into("<I", s98, 0x20, 4)
struct.pack_into("<I", s98, 0x24, 7_987_200)
s98.extend(bytes([0x01, 0x10, 0x80, 0xFE, 0x80, 0x01, 0xFF, 0xFD]))

xgm = bytearray(0x104)
xgm[:4] = b"XGM "
for index in range(63):
    struct.pack_into("<H", xgm, 4 + index * 4, 0xFFFF)
xgm[0x102] = 1
xgm.extend(struct.pack("<I", 1) + b"\x7f")

seeds = {
    "vgm_parse": vgm,
    "mdx_parse": mdx,
    "pdx_parse": pdx,
    "mdx_package": struct.pack("<I", len(mdx)) + mdx + pdx,
    "s98_parse": s98,
    "xgm_parse": xgm,
}
for target, data in seeds.items():
    if len(data) > 65_536:
        raise ValueError(f"seed for {target} exceeds the fuzz input limit")
    directory = corpus / target
    directory.mkdir(parents=True, exist_ok=True)
    (directory / hashlib.sha1(data).hexdigest()).write_bytes(data)

directory = corpus / "chipstream_vgm"
directory.mkdir(parents=True, exist_ok=True)
for path in sorted((assets / "vgm").glob("*_a4*.vgm")):
    data = path.read_bytes()
    if len(data) > 65_536:
        raise ValueError(f"seed {path} exceeds the fuzz input limit")
    (directory / hashlib.sha1(data).hexdigest()).write_bytes(data)