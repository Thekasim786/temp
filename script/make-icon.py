"""Draws Knurl's icon: a knurled grip, a lattice of raised diamonds as on a tool's handle.

One set of shapes makes all of it, so the pictures never drift apart:

    assets/icon/knurl.svg      for the website and documents
    assets/icon/knurl.ico      for Windows (the executable, its windows, the installer)
    assets/icon/knurl-256.png  for the README

Needs Pillow. Run from anywhere:  python -I script/make-icon.py
"""

from pathlib import Path

from PIL import Image, ImageDraw

OUT = Path(__file__).resolve().parent.parent / "assets" / "icon"

# Sizes Windows asks an icon for, from the taskbar to large Explorer views.
ICO_SIZES = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256]
# Drawn this many times larger, then scaled down: smooth edges at every size.
SUPER = 8

TILE = "#171a22"
TILE_EDGE = "#2b303c"
CORNER = 0.22  # of the side
# Each diamond is a little pyramid lit from the top left: its four faces.
FACES = {"nw": "#ffd27a", "ne": "#f5a524", "sw": "#d9821a", "se": "#a3560f"}


def diamonds(size):
    """The diamonds, in a unit square: (centre x, centre y, half diagonal).

    3 by 3, standing on a corner. Small icons have few pixels to spend: there the lattice
    fills more of the tile, and below 24 pixels its grooves widen, or they would vanish."""
    step = 0.135 if size <= 32 else 0.12
    half = step * (0.80 if size < 24 else 0.86)
    return [
        (0.5 + (i - j) * step, 0.5 + (i + j - 2) * step, half)
        for i in range(3)
        for j in range(3)
    ]


def faces(x, y, r):
    """The four faces of the pyramid at (x, y): name and corners."""
    n, e, s, w, top = (x, y - r), (x + r, y), (x, y + r), (x - r, y), (x, y)
    return [("nw", [w, n, top]), ("ne", [n, e, top]), ("sw", [s, w, top]), ("se", [e, s, top])]


def svg():
    size = 256
    px = lambda v: f"{v * size:.2f}"
    parts = [
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {size} {size}" width="{size}" height="{size}">',
        "<title>Knurl</title>",
        f'<rect x="2" y="2" width="{size - 4}" height="{size - 4}" rx="{px(CORNER)}" '
        f'fill="{TILE}" stroke="{TILE_EDGE}" stroke-width="4"/>',
    ]
    for x, y, r in diamonds(256):
        for name, corners in faces(x, y, r):
            points = " ".join(f"{px(cx)},{px(cy)}" for cx, cy in corners)
            parts.append(f'<polygon points="{points}" fill="{FACES[name]}"/>')
    parts.append("</svg>")
    return "\n".join(parts) + "\n"


def picture(size):
    big = size * SUPER
    image = Image.new("RGBA", (big, big), (0, 0, 0, 0))
    draw = ImageDraw.Draw(image)
    edge = max(1, round(big / 64))
    draw.rounded_rectangle(
        [edge // 2, edge // 2, big - 1 - edge // 2, big - 1 - edge // 2],
        radius=round(CORNER * big),
        fill=TILE,
        outline=TILE_EDGE,
        width=edge,
    )
    for x, y, r in diamonds(size):
        for name, corners in faces(x, y, r):
            draw.polygon([(cx * big, cy * big) for cx, cy in corners], fill=FACES[name])
    return image.resize((size, size), Image.LANCZOS)


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    with open(OUT / "knurl.svg", "w", encoding="utf-8", newline="\n") as file:
        file.write(svg())
    pictures = [picture(size) for size in ICO_SIZES]
    largest = pictures[-1]
    largest.save(OUT / "knurl-256.png", optimize=True)
    # Each size as drawn, not scaled from the largest.
    largest.save(
        OUT / "knurl.ico",
        sizes=[(s, s) for s in ICO_SIZES],
        append_images=pictures[:-1],
    )
    print(f"wrote {OUT}")


if __name__ == "__main__":
    main()
