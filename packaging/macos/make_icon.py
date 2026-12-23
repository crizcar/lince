"""Put the lynx on the rounded plate macOS app icons have.

    python packaging/macos/make_icon.py

Reads assets/icon/lynx.png and writes packaging/macos/icon.png, which build.sh
turns into lince.icns. Needs Pillow; the build does not run it.
"""

from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parents[2]
SIDE = 1024
# Apple's icon grid: an 824 px plate on a 1024 px canvas.
PLATE, RADIUS = 824, 185
TOP, BOTTOM = (255, 248, 234), (244, 205, 140)
LYNX = 660
SMOOTH = 4

margin = (SIDE - PLATE) // 2
mask = Image.new("L", (SIDE * SMOOTH, SIDE * SMOOTH), 0)
ImageDraw.Draw(mask).rounded_rectangle(
    [margin * SMOOTH, margin * SMOOTH, (SIDE - margin) * SMOOTH - 1, (SIDE - margin) * SMOOTH - 1],
    RADIUS * SMOOTH,
    fill=255,
)
mask = mask.resize((SIDE, SIDE), Image.LANCZOS)

shade = Image.new("RGB", (1, SIDE))
for y in range(SIDE):
    t = min(max((y - margin) / PLATE, 0), 1)
    shade.putpixel((0, y), tuple(round(a + (b - a) * t) for a, b in zip(TOP, BOTTOM)))
icon = shade.resize((SIDE, SIDE)).convert("RGBA")
icon.putalpha(mask)

lynx = Image.open(ROOT / "assets/icon/lynx.png").convert("RGBA")
lynx = lynx.crop(lynx.getchannel("A").getbbox())
scale = LYNX / max(lynx.size)
lynx = lynx.resize((round(lynx.width * scale), round(lynx.height * scale)), Image.LANCZOS)
icon.alpha_composite(lynx, ((SIDE - lynx.width) // 2, (SIDE - lynx.height) // 2))
icon.save(ROOT / "packaging/macos/icon.png", optimize=True)
