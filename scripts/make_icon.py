"""Build assets/orchid.ico from the mark's vector paths (decision 0011).

Usage:  python scripts/make_icon.py [--preview out.png]

The SVGs in assets/ are the source of truth for the in-app mark; this script
redraws the same Bézier petals with Pillow (no SVG renderer needed) so the
icon frames can be tuned per size:

* Every frame, 16 to 256 px: a blue rounded tile with the mark in white
  (decisions 0024-0026). Windows picks different sizes for the taskbar,
  Start, Alt+Tab and Explorer, so they must all be the same icon.
"""
import math
import sys
from PIL import Image, ImageDraw

BLUE = (0x3B, 0x82, 0xF6)
# One petal of each layer, in the 64x64 viewBox of the SVGs.
SOLID = [((32, 6), (39, 10.8), (41.8, 16.8), (37.8, 23.2)), ((37.8, 23.2), (36.2, 25.6), (33.8, 25.8), (32, 24.2)),
         ((32, 24.2), (30.2, 25.8), (27.8, 25.6), (26.2, 23.2)), ((26.2, 23.2), (22.2, 16.8), (25, 10.8), (32, 6))]
FAINT = [((32, 5), (37.5, 10.5), (38, 17.5), (34.5, 23)), ((34.5, 23), (34.5, 23), (29.5, 23), (29.5, 23)),
         ((29.5, 23), (26, 17.5), (26.5, 10.5), (32, 5))]


def bezier(seg, steps=40):
    (x0, y0), (x1, y1), (x2, y2), (x3, y3) = seg
    for i in range(steps + 1):
        t = i / steps
        u = 1 - t
        yield (u**3 * x0 + 3 * u * u * t * x1 + 3 * u * t * t * x2 + t**3 * x3,
               u**3 * y0 + 3 * u * u * t * y1 + 3 * u * t * t * y2 + t**3 * y3)


def petal(segs, angle_deg):
    a = math.radians(angle_deg)
    ca, sa = math.cos(a), math.sin(a)
    pts = [p for s in segs for p in bezier(s)]
    return [(32 + (x - 32) * ca - (y - 32) * sa, 32 + (x - 32) * sa + (y - 32) * ca) for x, y in pts]


def render(size, faint_alpha=0.0, fill=1.0, center=False):
    """`fill`: scale about the centre (1.0 = as in the SVG). `center`: move the
    flower's bounding box to the middle (the pentagon sits a little high)."""
    ss = 16
    big = size * ss
    shapes = [(petal(FAINT, 36 + 72 * k), faint_alpha) for k in range(5)] if faint_alpha > 0 else []
    shapes += [(petal(SOLID, 72 * k), 1.0) for k in range(5)]
    pts = [p for poly, _ in shapes for p in poly]
    dy = 0.0
    if center:
        ys = [y for _, y in pts]
        dy = 32 - (min(ys) + max(ys)) / 2
    img = Image.new('RGBA', (big, big), (0, 0, 0, 0))
    for poly, alpha in shapes:
        layer = Image.new('RGBA', (big, big), (0, 0, 0, 0))
        mapped = [((32 + (x - 32) * fill) * big / 64, (32 + (y + dy - 32) * fill) * big / 64) for x, y in poly]
        ImageDraw.Draw(layer).polygon(mapped, fill=BLUE + (round(255 * alpha),))
        img = Image.alpha_composite(img, layer)
    return img.resize((size, size), Image.LANCZOS)


WHITE = (255, 255, 255)


def render_tile(size, cover=0.92, share=0.70, faint_alpha=0.45, radius=0.22):
    """The mark in white on a blue rounded square covering `cover` of the
    tile; the solid mark spans `share` of the tile (decision 0024)."""
    ss = 16
    big = size * ss
    img = Image.new('RGBA', (big, big), (0, 0, 0, 0))
    m = round((1 - cover) / 2 * big)
    ImageDraw.Draw(img).rounded_rectangle([m, m, big - m - 1, big - m - 1], radius=round(radius * big), fill=BLUE + (255,))
    shapes = [(petal(FAINT, 36 + 72 * k), faint_alpha) for k in range(5)] + [(petal(SOLID, 72 * k), 1.0) for k in range(5)]
    ys = [y for poly, _ in shapes for _, y in poly]
    dy = 32 - (min(ys) + max(ys)) / 2
    fill = share * fill_for_tile() / 0.96
    for poly, alpha in shapes:
        layer = Image.new('RGBA', (big, big), (0, 0, 0, 0))
        mapped = [((32 + (x - 32) * fill) * big / 64, (32 + (y + dy - 32) * fill) * big / 64) for x, y in poly]
        ImageDraw.Draw(layer).polygon(mapped, fill=WHITE + (round(255 * alpha),))
        img = Image.alpha_composite(img, layer)
    return img.resize((size, size), Image.LANCZOS)


def fill_for_tile():
    """Scale that makes the solid mark's widest extent reach ~96% of the tile."""
    pts = [p for k in range(5) for p in petal(SOLID, 72 * k)]
    xs = [x for x, _ in pts]
    ys = [y for _, y in pts]
    extent = max(max(xs) - min(xs), max(ys) - min(ys))
    return 0.96 * 64 / extent


FRAMES = {
    16: dict(tile=True),
    20: dict(tile=True),
    24: dict(tile=True),
    32: dict(tile=True),
    48: dict(tile=True),
    64: dict(tile=True),
    256: dict(tile=True),
}


def preview(path):
    from PIL import ImageFont  # noqa: F401  (default font only)
    variants = [
        ('A  now', lambda s: Image.open('assets/orchid.ico').ico.getimage((s, s)).convert('RGBA')),
        ('B  solid, filled', lambda s: render(s, fill=fill_for_tile(), center=True)),
        ('C  full, filled', lambda s: render(s, faint_alpha=0.6, fill=1.15, center=True)),
    ]
    zoom = 4
    tiles = [24, 32]
    w = 40 + len(variants) * 2 * (max(tiles) * zoom + 24)
    out = Image.new('RGBA', (w, 2 * (max(tiles) * zoom + 60) + 20), (255, 255, 255, 255))
    d = ImageDraw.Draw(out)
    for row, bg in enumerate([(32, 32, 32, 255), (243, 243, 243, 255)]):
        y = 10 + row * (max(tiles) * zoom + 60)
        out.paste(bg, (0, y, w, y + max(tiles) * zoom + 50))
        x = 20
        for name, make in variants:
            for s in tiles:
                img = make(s).resize((s * zoom, s * zoom), Image.NEAREST)
                out.alpha_composite(img, (x, y + 30))
                d.text((x, y + 8), f'{name} {s}px', fill=(200, 200, 200) if row == 0 else (60, 60, 60))
                x += max(tiles) * zoom + 24
    out.save(path)


if __name__ == '__main__':
    if '--preview' in sys.argv:
        preview(sys.argv[sys.argv.index('--preview') + 1])
    else:
        frames = [render_tile(s) if FRAMES[s].get('tile') else render(s, **FRAMES[s]) for s in sorted(FRAMES)]
        frames[-1].save('assets/orchid.ico', sizes=[(s, s) for s in sorted(FRAMES)], append_images=frames[:-1])
        print('wrote assets/orchid.ico', sorted(FRAMES))
