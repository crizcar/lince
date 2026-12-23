"""Turn the lynx logo artwork into the coverage mask the tray icon is drawn from.

    python assets/icon/make_mask.py <artwork.jpeg|png>

The artwork is a flat 3-colour lynx head (dark brown body, amber eyes,
cream nose and chin) on a white background. Every pixel is classified by
colour, then the classes are box-averaged down to MASK x MASK, which gives
anti-aliased coverage. Output:

- crates/app/src/lynx.mask: MASK*MASK*4 bytes, row-major, one byte of
  coverage per channel: body, eye socket (amber + pupil), amber, cream.
  `crates/app/src/icon.rs` recolours these at runtime, so the icon follows
  the taskbar theme.
- assets/icon/lynx.png: a clean 1024 px transparent rendering (README, etc.).

Needs Pillow, NumPy and SciPy. Only for regenerating the mask; the build
does not run it.
"""

import sys
from pathlib import Path

import numpy as np
from PIL import Image
from scipy import ndimage

MASK = 128
ROOT = Path(__file__).resolve().parents[2]

BODY = np.array([46, 28, 14])
AMBER = np.array([240, 168, 58])
CREAM = np.array([252, 234, 204])
WHITE = np.array([253, 253, 253])


def big_parts(m: np.ndarray, min_share: float = 0.2) -> np.ndarray:
    """Keep the connected parts at least `min_share` of the largest one."""
    lab, n = ndimage.label(m)
    if n == 0:
        return m
    sizes = ndimage.sum(m, lab, range(1, n + 1))
    keep = np.flatnonzero(sizes >= sizes.max() * min_share) + 1
    return np.isin(lab, keep)


def main(src: str) -> None:
    img = np.asarray(Image.open(src).convert("RGB")).astype(np.int32)
    # Only the big logo: the artwork also shows small previews underneath.
    img = img[: int(img.shape[0] * 0.75)]
    palette = np.stack([WHITE, BODY, AMBER, CREAM])
    dist = ((img[:, :, None, :] - palette[None, None]) ** 2).sum(-1)
    cls = dist.argmin(-1)

    body = ndimage.binary_fill_holes(cls != 0)
    body = ndimage.binary_opening(body, iterations=2)  # drop JPEG specks
    # Anti-aliased edges (brown fading into white) can land on amber or
    # cream; keep only the real shapes, not those thin fringes.
    amber = big_parts((cls == 2) & body)
    cream = big_parts((cls == 3) & body)
    # Eye sockets: close the amber shapes over the slit pupils.
    disk = ndimage.generate_binary_structure(2, 1)
    socket = ndimage.binary_closing(amber, disk, iterations=14) & body
    socket |= amber

    ys, xs = np.nonzero(body)
    y0, y1, x0, x1 = ys.min(), ys.max() + 1, xs.min(), xs.max() + 1
    side = int(max(y1 - y0, x1 - x0) * 1.04)
    side += (-side) % MASK
    cy, cx = (y0 + y1) // 2, (x0 + x1) // 2

    def square(m: np.ndarray) -> np.ndarray:
        out = np.zeros((side, side), np.float32)
        top, left = cy - side // 2, cx - side // 2
        sy0, sx0 = max(top, 0), max(left, 0)
        sy1, sx1 = min(top + side, m.shape[0]), min(left + side, m.shape[1])
        out[sy0 - top : sy1 - top, sx0 - left : sx1 - left] = m[sy0:sy1, sx0:sx1]
        return out

    def shrink(m: np.ndarray, n: int) -> np.ndarray:
        k = m.shape[0] // n
        return m[: n * k, : n * k].reshape(n, k, n, k).mean((1, 3))

    chans = [square(c) for c in (body, socket, amber, cream)]
    mask = np.stack([shrink(c, MASK) for c in chans], -1)
    out = ROOT / "crates/app/src/lynx.mask"
    out.write_bytes(np.round(mask * 255).astype(np.uint8).tobytes())

    # Clean rendering, composited the same way icon.rs does (light theme).
    b, a, c = (ch[..., None] for ch in (chans[0], chans[2], chans[3]))
    rgb = BODY * (1 - a) + AMBER * a
    rgb = rgb * (1 - c) + CREAM * c
    rgba = np.concatenate([rgb, b * 255], -1)
    png = Image.fromarray(np.round(rgba).astype(np.uint8), "RGBA")
    png.resize((1024, 1024), Image.LANCZOS).save(
        ROOT / "assets/icon/lynx.png", optimize=True
    )
    print(f"{out}: {MASK}x{MASK}x4 from a {side}px square")


if __name__ == "__main__":
    main(sys.argv[1])
