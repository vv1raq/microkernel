#!/usr/bin/env python3
"""Decode the framebuffer dump and validate the EL0 demo for one pixel format.

Geometry comes from /tmp/fb_geom.txt, written by patch_dts.py. A wrong stride
shears the image, so the border/corner checks fail; a wrong channel order makes
the red/green/blue corners fail; a wrong row pitch leaves non-zero padding or
overruns the visible row.
"""
import struct
import sys

TOL = 0  # exact check for 24/32-bit formats

try:
    geom = open("/tmp/fb_geom.txt", "r", encoding="utf-8").read().split()
    fmt, W, H, STRIDE, BPP, SIZE = (
        geom[0],
        int(geom[1]),
        int(geom[2]),
        int(geom[3]),
        int(geom[4]),
        int(geom[5]),
    )
    data = open("/tmp/fb.raw", "rb").read()
except (FileNotFoundError, IndexError, ValueError) as e:
    raise SystemExit(f"FAIL: missing geometry or dump: {e}")

bps = BPP // 8
if STRIDE <= W * bps:
    raise SystemExit("FAIL: test geometry has no padding")
if len(data) < STRIDE * H:
    raise SystemExit(f"FAIL: dump too small ({len(data)} bytes)")

TOL = 0 if BPP >= 24 else 12


def raw_pixel(x, y):
    off = y * STRIDE + x * bps
    return data[off : off + bps]


def decode(x, y):
    """Return (r, g, b) for the pixel at x, y."""
    p = raw_pixel(x, y)
    if fmt in ("a8r8g8b8", "x8r8g8b8"):
        # Native value 0xAARRGGBB is stored little-endian: B, G, R, A.
        return p[2], p[1], p[0]
    if fmt in ("a8b8g8r8", "x8b8g8r8"):
        # Native value 0xAABBGGRR is stored little-endian: R, G, B, A.
        return p[0], p[1], p[2]
    if fmt == "r8g8b8":
        return p[2], p[1], p[0]
    v = struct.unpack_from("<H", p, 0)[0]
    if fmt == "r5g6b5":
        return ((v >> 11) & 31) * 255 // 31, ((v >> 5) & 63) * 255 // 63, (v & 31) * 255 // 31
    # x1r5g5b5 / a1r5g5b5: one unused/alpha bit at the top, 5-5-5 below it.
    return ((v >> 10) & 31) * 255 // 31, ((v >> 5) & 31) * 255 // 31, (v & 31) * 255 // 31


checks = []


def chk(name, got, want, tol=TOL):
    ok = all(abs(int(a) - int(b)) <= tol for a, b in zip(got, want))
    checks.append(ok)
    label = "ok   " if ok else "FAIL "
    print(f"{label}{name}: got {got} want {want} (tol {tol})")


# Geometry and channel order: the four corner squares.
chk("top-left red corner", decode(24, 24), (255, 0, 0))
chk("top-right green corner", decode(295, 24), (0, 255, 0))
chk("bottom-left blue corner", decode(24, 175), (0, 0, 255))
chk("bottom-right white corner", decode(295, 175), (255, 255, 255))

# Stride: the top border checker must stay on the same row, and the visible
# gradient must not be sheared at the bottom of the screen.
chk("top-left checker white", decode(0, 0), (255, 255, 255))
chk("checker cell black", decode(8, 0), (0, 0, 0))
# The bottom border starts at H-12; its first cell is on (white) and the next
# 8-pixel cell is off (black), which also proves the last rows were blitted.
chk("bottom border checker white", decode(0, 188), (255, 255, 255))
chk("bottom border checker black", decode(0, 199), (0, 0, 0))
chk("gradient centre", decode(160, 100), (127, 128, 128))
chk("status band background", decode(14, 133), (12, 12, 24))

# Every byte between the visible row and the next must stay zero: present copied
# the full `stride`, not just `width * bpp / 8`.
pad = data[W * bps : STRIDE]
pad_ok = all(b == 0 for b in pad)
checks.append(pad_ok)
print(("ok   " if pad_ok else "FAIL ") + f"row padding zero ({len(pad)} bytes)")

# One of the three cycling indicator colours must be somewhere in the band.
palette = [(255, 64, 64), (64, 255, 64), (64, 64, 255)]
found = False
for y in range(137, 149):
    for x in range(12, 308):
        px = decode(x, y)
        if any(all(abs(a - b) <= TOL for a, b in zip(px, want)) for want in palette):
            found = True
            break
    if found:
        break
checks.append(found)
print(("ok   " if found else "FAIL ") + "moving indicator block present")

print(f"FRAMEBUFFER {fmt.upper()} {'PASS' if all(checks) else 'FAIL'}")
raise SystemExit(0 if all(checks) else 1)
