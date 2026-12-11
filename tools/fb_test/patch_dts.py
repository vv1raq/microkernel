#!/usr/bin/env python3
"""Insert a reserved-memory carveout and a simple-framebuffer into QEMU's DTS.

Usage: patch_dts.py [format]

The synthetic panel is 320x200 with a deliberately padded stride
(stride > width * bpp / 8) so that a blit which ignores `stride` shears the
image diagonally. Geometry is written to /tmp/fb_geom.txt for the analyzer.
"""
import sys

FORMATS = {
    "a8r8g8b8": 32,
    "x8r8g8b8": 32,
    "a8b8g8r8": 32,
    "x8b8g8r8": 32,
    "r5g6b5": 16,
    "x1r5g5b5": 16,
    "a1r5g5b5": 16,
    "r8g8b8": 24,
}

fmt = sys.argv[1] if len(sys.argv) > 1 else "a8r8g8b8"
if fmt not in FORMATS:
    sys.exit(f"unknown format {fmt}")

width, height = 320, 200
bps = FORMATS[fmt] // 8
packed = width * bps
# Round the packed row up to 64 bytes, then add one 64-byte pad. Every format
# therefore has a stride strictly larger than the visible row.
stride = ((packed + 63) // 64) * 64 + 64
size = 0x0100_0000

path = "/tmp/virt.dts"
text = open(path, "r", encoding="utf-8").read()

fb = f"""\t\tframebuffer@50000000 {{
\t\t\tcompatible = "simple-framebuffer";
\t\t\treg = <0x00 0x50000000 0x01000000>;
\t\t\twidth = <0x{width:x}>;
\t\t\theight = <0x{height:x}>;
\t\t\tstride = <0x{stride:x}>;
\t\t\tformat = "{fmt}";
\t\t}};
"""

reserved = """\treserved-memory {
\t\t#address-cells = <0x02>;
\t\t#size-cells = <0x02>;
\t\tranges;

\t\tframebuffer@50000000 {
\t\t\treg = <0x00 0x50000000 0x00 0x01000000>;
\t\t\tno-map;
\t\t};
\t};

"""

marker = "\tchosen {\n"
if marker not in text:
    sys.exit("chosen node not found")
text = text.replace(marker, reserved + marker, 1)

# DTC requires properties before subnodes: append the framebuffer node after the
# existing chosen properties, just before the closing brace.
start = text.index(marker)
end = text.index("\n\t};\n", start)
text = text[: end + 1] + fb + text[end + 1 :]

open(path, "w", encoding="utf-8").write(text)
with open("/tmp/fb_geom.txt", "w", encoding="utf-8") as g:
    g.write(f"{fmt} {width} {height} {stride} {FORMATS[fmt]} {size}\n")
print(f"patched /tmp/virt.dts: {fmt} {width}x{height} stride={stride}")
