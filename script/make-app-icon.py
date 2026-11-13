"""Draws I's app icon: an infinity sign on a dark rounded square.

    /usr/bin/python3 script/make-app-icon.py

Writes crates/zed/resources/app-icon{,-dev,-nightly,-preview}{,@2x}.png.
The infinity is one ribbon that crosses over itself, shaded from cyan to
violet along its length. Drawn at 4x and scaled down for smooth edges.
"""
import math
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "crates" / "zed" / "resources"

SCALE = 4
SIZE = 1024 * SCALE
# macOS icon grid: the shape is 824 of 1024, centred, corner radius ~185.
INSET = 100 * SCALE
RADIUS = 185 * SCALE

CYAN = (56, 225, 255)
BLUE = (88, 140, 255)
VIOLET = (178, 102, 255)


def mix(a, b, t):
    return tuple(round(a[i] + (b[i] - a[i]) * t) for i in range(3))


def ribbon_color(t):
    """Colour at position t (0..1) along the ribbon: cyan, blue, violet, back."""
    t = t % 1.0
    if t < 0.5:
        u = t / 0.5
        return mix(CYAN, BLUE, u) if u < 0.5 else mix(BLUE, VIOLET, (u - 0.5) * 2)
    u = (t - 0.5) / 0.5
    return mix(VIOLET, BLUE, u) if u < 0.5 else mix(BLUE, CYAN, (u - 0.5) * 2)


def background():
    tile = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    # A soft top-to-bottom gradient, near black.
    gradient = Image.new("RGBA", (SIZE, SIZE))
    top, bottom = (36, 38, 48), (12, 13, 18)
    draw = ImageDraw.Draw(gradient)
    for y in range(SIZE):
        draw.line([(0, y), (SIZE, y)], fill=mix(top, bottom, y / SIZE) + (255,))
    mask = Image.new("L", (SIZE, SIZE), 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        [INSET, INSET, SIZE - INSET, SIZE - INSET], radius=RADIUS, fill=255
    )
    tile.paste(gradient, (0, 0), mask)
    # A thin light rim along the top edge, like glass.
    rim = Image.new("L", (SIZE, SIZE), 0)
    ImageDraw.Draw(rim).rounded_rectangle(
        [INSET, INSET, SIZE - INSET, SIZE - INSET], radius=RADIUS, outline=255, width=3 * SCALE
    )
    fade = Image.new("L", (SIZE, SIZE))
    ImageDraw.Draw(fade).rectangle([0, 0, SIZE, SIZE], fill=0)
    for y in range(INSET, SIZE // 2):
        ImageDraw.Draw(fade).line([(0, y), (SIZE, y)], fill=round(70 * (1 - (y - INSET) / (SIZE // 2 - INSET))))
    rim = Image.composite(rim, Image.new("L", (SIZE, SIZE), 0), fade)
    tile.paste((255, 255, 255, 255), (0, 0), rim)
    return tile, mask


def lemniscate(t, a, cx, cy):
    """A point on the infinity curve (lemniscate of Bernoulli)."""
    s, c = math.sin(t), math.cos(t)
    d = 1 + s * s
    return cx + a * c / d, cy + a * s * c / d


def draw_ribbon(layer, points, width, start, end, edge=None):
    draw = ImageDraw.Draw(layer)
    r = width / 2
    for i in range(start, end):
        x, y, t = points[i]
        if edge:
            draw.ellipse([x - r - edge[0], y - r - edge[0], x + r + edge[0], y + r + edge[0]], fill=edge[1])
    for i in range(start, end):
        x, y, t = points[i]
        draw.ellipse([x - r, y - r, x + r, y + r], fill=ribbon_color(t) + (255,))


def infinity_layer():
    layer = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    cx = cy = SIZE / 2
    a = 330 * SCALE
    width = 92 * SCALE
    steps = 2400
    points = []
    for i in range(steps):
        t = 2 * math.pi * i / steps
        x, y = lemniscate(t, a, cx, cy)
        points.append((x, y, i / steps))
    # The curve passes the centre at t = pi/2 and 3pi/2. Draw the whole ribbon,
    # then redraw a short stretch around the second crossing on top, with a
    # dark edge, so it reads as one ribbon passing over the other.
    draw_ribbon(layer, points, width, 0, steps)
    # The curve crosses itself at the centre (t = pi/2 and 3pi/2). Inside a
    # circle around the centre, redraw the second pass on top with a gap in
    # the background colour, so one ribbon clearly passes over the other.
    # Outside that circle nothing changes, so there are no seams.
    cross = int(steps * 0.75)
    over = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    gap_color = mix((36, 38, 48), (12, 13, 18), 0.5) + (255,)
    gap = ImageDraw.Draw(over)
    r = width / 2 + 16 * SCALE
    span = range(cross - int(steps * 0.12), cross + int(steps * 0.12))
    for i in span:
        x, y, _ = points[i]
        gap.ellipse([x - r, y - r, x + r, y + r], fill=gap_color)
    draw_ribbon(over, points, width, span.start, span.stop)
    clip = Image.new("L", (SIZE, SIZE), 0)
    R = width * 1.15
    ImageDraw.Draw(clip).ellipse([cx - R, cy - R, cx + R, cy + R], fill=255)
    clip = clip.filter(ImageFilter.GaussianBlur(6 * SCALE))
    layer.paste(over, (0, 0), Image.composite(over.getchannel("A"), Image.new("L", (SIZE, SIZE), 0), clip))
    return layer


def main():
    tile, mask = background()
    ribbon = infinity_layer()
    # A soft glow under the ribbon.
    glow = ribbon.filter(ImageFilter.GaussianBlur(40 * SCALE))
    glow_alpha = glow.getchannel("A").point(lambda v: round(v * 0.55))
    glow.putalpha(glow_alpha)
    icon = Image.alpha_composite(tile, Image.composite(glow, Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0)), mask))
    icon = Image.alpha_composite(icon, ribbon)
    big = icon.resize((1024, 1024), Image.LANCZOS)
    small = icon.resize((512, 512), Image.LANCZOS)
    for channel in ["", "-dev", "-nightly", "-preview"]:
        big.save(OUT / f"app-icon{channel}@2x.png")
        small.save(OUT / f"app-icon{channel}.png")
    print("wrote", ", ".join(f"app-icon{c}{{,@2x}}.png" for c in ["", "-dev", "-nightly", "-preview"]))


if __name__ == "__main__":
    main()
