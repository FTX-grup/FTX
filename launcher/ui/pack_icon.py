"""Square instance thumbnails and FTX cube artwork."""
from __future__ import annotations

from io import BytesIO
from pathlib import Path

from PIL import Image, ImageDraw, ImageOps

from launcher.i18n import tr

PALETTES = (
    ("#C4B5FD", "#8B5CF6", "#5B21B6"),
    ("#A5F3FC", "#06B6D4", "#155E75"),
    ("#99F6E4", "#14B8A6", "#115E59"),
    ("#FDBA74", "#F97316", "#9A3412"),
    ("#FBCFE8", "#EC4899", "#9D174D"),
    ("#BFDBFE", "#3B82F6", "#1E40AF"),
)


def glyph(name: str) -> Image.Image:
    """Use the same small line icons even on systems missing symbol fonts."""
    image = Image.new("RGBA", (64, 64))
    draw = ImageDraw.Draw(image)
    ink = "#BCB9CC"

    def line(*points):
        draw.line(points, ink, width=6, joint="curve")

    if name == "shuffle":
        draw.arc((7, 7, 57, 57), 195, 331, ink, width=6)
        draw.arc((7, 7, 57, 57), 15, 151, ink, width=6)
        line((39, 22), (56, 22), (56, 5))
        line((8, 59), (8, 42), (25, 42))
    elif name == "star":
        for x, y, r in ((25, 37, 21), (49, 13, 10)):
            m = r // 3
            draw.polygon([(x, y-r), (x+m, y-m), (x+r, y), (x+m, y+m),
                          (x, y+r), (x-m, y+m), (x-r, y), (x-m, y-m)], ink)
    elif name == "chevron":
        line((9, 21), (32, 44), (55, 21))
    elif name == "folder":
        draw.line([(6, 22), (6, 15), (9, 12), (25, 12), (32, 19), (55, 19), (58, 22),
                   (58, 49), (55, 52), (9, 52), (6, 49), (6, 22)], "#C4B5FD", width=5, joint="curve")
    else:
        line((7, 38), (7, 55), (57, 55), (57, 38))
        line((32, 6), (32, 39))
        y, tip = (22, 6) if name == "upload" else (23, 39)
        line((16, y), (32, tip), (48, y))
    return image


def cube(palette: int = 0) -> Image.Image:
    top, left, right = PALETTES[palette]
    image = Image.new("RGBA", (256, 256))
    draw = ImageDraw.Draw(image)
    a, b, c, d, e, f = (128, 16), (226, 72), (226, 184), (128, 240), (30, 184), (30, 72)
    center = (128, 128)
    draw.polygon([a, b, center, f], top)
    draw.polygon([f, center, d, e], left)
    draw.polygon([center, b, c, d], right)
    for line in ([a, b, c, d, e, f, a, b], [f, center, b], [center, d]):
        draw.line(line, "#18181D", width=8, joint="curve")
    return image


def read_icon(path: Path) -> Image.Image:
    with Image.open(path) as image:
        if image.width * image.height > 24_000_000:
            raise ValueError(tr("image_size"))
        return ImageOps.fit(ImageOps.exif_transpose(image).convert("RGBA"), (256, 256), Image.Resampling.LANCZOS)


def decorate(image: Image.Image, palette: int) -> Image.Image:
    result = image.copy()
    draw = ImageDraw.Draw(result)
    for x, y, radius in ((211, 49, 36), (176, 20, 14), (42, 201, 27)):
        step = radius // 4
        draw.polygon([(x, y - radius), (x + step, y - step), (x + radius, y), (x + step, y + step),
                      (x, y + radius), (x - step, y + step), (x - radius, y), (x - step, y - step)],
                     fill=PALETTES[palette][0], outline="#18181D", width=3)
    return result


def png_bytes(image: Image.Image) -> bytes:
    with BytesIO() as output:
        image.save(output, format="PNG")
        return output.getvalue()
