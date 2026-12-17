"""Render the installer art from Foxy's poses: the wizard side image, the small header image and the app icon.

    python brand/foxy/tools/installer_art.py

Writes brand/foxy/installer/wizard-<scale>.png and small-<scale>.png (one per Windows DPI scale, at the exact
image-area sizes Inno Setup's modern wizard uses, so nothing is ever stretched or blurred) and installer/foxy.ico
(16-256 px). Every image is composed directly at its final size and the fox is only ever scaled down, from the
large source poses, with Lanczos: crisp at every DPI.
"""
from pathlib import Path
import sys

from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageFont

BRAND = Path(__file__).resolve().parents[1]
ROOT = BRAND.parents[1]
OUT = BRAND / "installer"
FONTS = Path("C:/Windows/Fonts")
sys.path.insert(0, str(Path(__file__).resolve().parent))
from banner import cursor  # noqa: E402  (the approved Foxy cursor, shared with the README banner)

# Claude desktop palette, with Foxy orange as the only accent.
BG_TOP = (48, 48, 46)  # #30302E
BG_BOTTOM = (31, 30, 29)  # #1F1E1D
SURFACE = (48, 48, 46)
TEXT = (250, 249, 245)  # #FAF9F5
MUTED = (184, 181, 172)
ORANGE = (255, 138, 31)  # #FF8A1F

# Inno Setup modern wizard image areas per DPI scale (jrsoftware.org/ishelp, WizardImageFile and
# WizardSmallImageFile). Setup picks the file that best matches the area, so each one is drawn 1:1.
WIZARD = {100: (202, 386), 125: (269, 515), 150: (336, 643), 175: (403, 772), 200: (430, 824), 225: (498, 953), 250: (534, 1022)}
SMALL = {100: 58, 125: 78, 150: 97, 175: 110, 200: 124, 250: 159}
ICON_SIZES = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256]


def pose(name):
    im = Image.open(BRAND / "poses" / f"{name}.png").convert("RGBA")
    return im.crop(im.getbbox())


def fit(im, w=None, h=None):
    """Scale down to a width or a height, keeping the aspect ratio."""
    if w is not None:
        size = (round(w), max(1, round(im.height * w / im.width)))
    else:
        size = (max(1, round(im.width * h / im.height)), round(h))
    return im.resize(size, Image.LANCZOS)


def vertical_gradient(w, h, top, bottom):
    img = Image.new("RGB", (w, h))
    d = ImageDraw.Draw(img)
    for y in range(h):
        t = y / max(1, h - 1)
        d.line([(0, y), (w, y)], fill=tuple(round(a + (b - a) * t) for a, b in zip(top, bottom)))
    return img.convert("RGBA")


def glow(w, h, box, strength, blur):
    """A soft orange glow inside `box` (fractions of w/h)."""
    mask = Image.new("L", (w, h), 0)
    x0, y0, x1, y1 = box
    ImageDraw.Draw(mask).ellipse([w * x0, h * y0, w * x1, h * y1], fill=strength)
    mask = mask.filter(ImageFilter.GaussianBlur(blur))
    layer = Image.new("RGBA", (w, h), ORANGE + (0,))
    layer.putalpha(mask)
    return layer


def font(file, px):
    return ImageFont.truetype(str(FONTS / file), max(1, round(px)))


def wizard_image(w, h):
    """The tall side image of the Welcome and Finished pages: wordmark on top, Foxy giving a thumbs-up below."""
    s = w / 202  # 1.0 at 100% DPI
    img = vertical_gradient(w, h, BG_TOP, BG_BOTTOM)
    img.alpha_composite(glow(w, h, (0.02, 0.50, 0.98, 0.92), 78, 30 * s))  # a warm halo behind Foxy's head

    d = ImageDraw.Draw(img)
    x0 = round(18 * s)
    title = font("segoeuib.ttf", 40 * s)
    d.text((x0, round(20 * s)), "Foxy", font=title, fill=TEXT)
    # A short orange rule under the wordmark: the only accent on the page.
    bar_y = round(76 * s)
    d.rounded_rectangle([x0 + round(2 * s), bar_y, x0 + round(30 * s), bar_y + max(2, round(3 * s))], radius=max(1, round(1.5 * s)), fill=ORANGE)
    tag = font("segoeui.ttf", 12.5 * s)
    for i, line in enumerate(["Uses your PC", "like a person."]):
        d.text((x0 + round(1 * s), round((88 + i * 17) * s)), line, font=tag, fill=MUTED)

    # Foxy's cursor, drifting toward the wordmark.
    # PIL polygons have no anti-aliasing: draw the cursor at 4x and scale it down smoothly.
    big = cursor(1.15 * s * 4)
    cur = big.resize((round(big.width / 4), round(big.height / 4)), Image.LANCZOS)
    img.alpha_composite(cur, (round(w - 58 * s), round(30 * s)))

    # Foxy, flush with the bottom edge (the bottom poses are drawn to sit on an edge).
    fox = fit(pose("bottom-happy"), w=w * 0.98)
    img.alpha_composite(fox, (round((w - fox.width) / 2 + 3 * s), h - fox.height))
    return img.convert("RGB")


def rounded_mask(size, radius):
    mask = Image.new("L", (size * 4, size * 4), 0)
    ImageDraw.Draw(mask).rounded_rectangle([0, 0, size * 4 - 1, size * 4 - 1], radius=radius * 4, fill=255)
    return mask.resize((size, size), Image.LANCZOS)


def small_image(n):
    """The header image (top-right of every inner page): Foxy peeking over the edge of a rounded dark tile."""
    tile = vertical_gradient(n, n, (58, 57, 54), (38, 37, 35))
    tile.alpha_composite(glow(n, n, (0.0, 0.25, 1.0, 1.25), 110, n * 0.14))
    fox = fit(pose("bottom-peek"), w=n * 1.06)
    tile.alpha_composite(fox, (round((n - fox.width) / 2), n - fox.height))
    radius = round(n * 0.22)
    out = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    out.paste(tile, (0, 0), rounded_mask(n, radius))
    # A hairline orange rim, so the tile reads on both dark and light headers.
    rim = Image.new("L", (n * 4, n * 4), 0)
    rd = ImageDraw.Draw(rim)
    rd.rounded_rectangle([0, 0, n * 4 - 1, n * 4 - 1], radius=radius * 4, outline=255, width=max(4, round(n * 4 / 58)))
    rim = rim.resize((n, n), Image.LANCZOS)
    rim = ImageChops.multiply(rim, Image.new("L", (n, n), 150))
    out.alpha_composite(Image.merge("RGBA", (*Image.new("RGB", (n, n), ORANGE).split(), rim)))
    return out


def icon_frame(n):
    """One icon size: Foxy peeking (head and paws), centred on a transparent square."""
    src = pose("bottom-peek")
    # Trim the outer paws so the face fills the square (the app's tray and window icons use the same framing).
    src = src.crop((round(src.width * 0.09), 0, round(src.width * 0.91), src.height))
    fox = fit(src, w=n) if src.width >= src.height else fit(src, h=n)
    if n <= 48:
        fox = fox.filter(ImageFilter.UnsharpMask(radius=0.6, percent=70, threshold=0))  # keep tiny sizes crisp
    frame = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    frame.alpha_composite(fox, ((n - fox.width) // 2, (n - fox.height) // 2))  # centred: sits right in the taskbar
    return frame


def save_png(im, path):
    """Plain zlib level 9, no `optimize`: Inno Setup 7's PNG decoder rejected one optimize-encoded image
    (wizard-125.png) with "crc error" at Setup start, although every other decoder read it fine."""
    im.save(path, format="PNG", compress_level=9)


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    for scale, (w, h) in WIZARD.items():
        p = OUT / f"wizard-{scale}.png"
        save_png(wizard_image(w, h), p)
        print(f"{p.relative_to(ROOT)}  {w}x{h}")
    for scale, n in SMALL.items():
        p = OUT / f"small-{scale}.png"
        save_png(small_image(n), p)
        print(f"{p.relative_to(ROOT)}  {n}x{n}")

    ico = ROOT / "installer" / "foxy.ico"
    ico.parent.mkdir(parents=True, exist_ok=True)
    frames = [icon_frame(n) for n in ICON_SIZES]
    # Pillow writes one entry per size from the largest frame unless the frames are given explicitly.
    frames[-1].save(ico, format="ICO", sizes=[(n, n) for n in ICON_SIZES], append_images=frames[:-1])
    print(f"{ico.relative_to(ROOT)}  {', '.join(map(str, ICON_SIZES))} px")

    # A contact sheet of the icon sizes, for review only (not shipped).
    sheet = Image.new("RGBA", (sum(ICON_SIZES) + 12 * len(ICON_SIZES), 270), (38, 38, 36, 255))
    x = 6
    for f in frames:
        sheet.alpha_composite(f, (x, 260 - f.height))
        x += f.width + 12
    if len(sys.argv) > 1:
        sheet.save(sys.argv[1])


if __name__ == "__main__":
    main()
