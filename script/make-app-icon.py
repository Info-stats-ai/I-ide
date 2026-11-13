"""Draws I's app icon: the drawing from the i-ide.dev home page, on black.

    /usr/bin/python3 script/make-app-icon.py

Many thin pale lines fan out at the top and bottom and pinch to a stem in the
middle: an I made of paths, or a funnel that opens both ways. The shape and
the colour are the home page's (`site/index.html`, "Hero art"), so the app
and the site carry the same mark.

Writes crates/zed/resources/app-icon{,-dev,-nightly,-preview}{,@2x}.png, and
with a path argument also writes a plain 512px copy there (for the website).
Drawn at 4x and scaled down for smooth lines.
"""
import math
import sys
from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "crates" / "zed" / "resources"

SCALE = 4
SIZE = 1024 * SCALE
# macOS icon grid: the shape is 824 of 1024, centred, corner radius ~185.
INSET = 100 * SCALE
RADIUS = 185 * SCALE
LINE = (235, 240, 245)  # the home page's line colour
BACKGROUND = (0, 0, 0)  # and its black


def draw_icon():
    box = SIZE - 2 * INSET
    layer = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    count = 64
    waist = box * 0.035
    top, height = INSET, box
    # Each line is drawn on its own layer and added, so where lines crowd
    # together (the stem) they brighten, as on the page.
    for i in range(count):
        side = (i / (count - 1)) * 2 - 1
        points = []
        for step in range(0, 141):
            y = step / 140
            flare = abs(2 * y - 1) ** 5
            wobble = math.sin(y * 7 + i * 0.09) * (0.004 + 0.012 * flare) * box
            x = SIZE / 2 + side * (waist + flare * box * 0.62) + wobble
            points.append((x, top + y * height))
        edge = 1 - abs(side) * 0.55
        stroke = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
        ImageDraw.Draw(stroke).line(points, fill=LINE + (round(255 * 0.42 * edge),), width=round(2.6 * SCALE), joint="curve")
        layer = Image.alpha_composite(layer, stroke)
    mask = Image.new("L", (SIZE, SIZE), 0)
    ImageDraw.Draw(mask).rounded_rectangle([INSET, INSET, SIZE - INSET, SIZE - INSET], radius=RADIUS, fill=255)
    tile = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    tile.paste(Image.new("RGBA", (SIZE, SIZE), BACKGROUND + (255,)), (0, 0), mask)
    tile.paste(Image.alpha_composite(Image.new("RGBA", (SIZE, SIZE), BACKGROUND + (255,)), layer), (0, 0), mask)
    # A hairline rim so the black square has an edge on dark wallpapers.
    rim = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    ImageDraw.Draw(rim).rounded_rectangle(
        [INSET, INSET, SIZE - INSET, SIZE - INSET], radius=RADIUS, outline=(255, 255, 255, 46), width=2 * SCALE
    )
    return Image.alpha_composite(tile, rim)


def main():
    icon = draw_icon()
    big = icon.resize((1024, 1024), Image.LANCZOS)
    small = icon.resize((512, 512), Image.LANCZOS)
    for channel in ["", "-dev", "-nightly", "-preview"]:
        big.save(OUT / f"app-icon{channel}@2x.png")
        small.save(OUT / f"app-icon{channel}.png")
    print("wrote", ", ".join(f"app-icon{c}{{,@2x}}.png" for c in ["", "-dev", "-nightly", "-preview"]))
    if len(sys.argv) > 1:
        small.save(sys.argv[1])
        print("wrote", sys.argv[1])


if __name__ == "__main__":
    main()
