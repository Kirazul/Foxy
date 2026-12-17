"""Render the README banner: Foxy peeking in from the right edge of a dark 'screen'.

Usage: python brand/foxy/tools/banner.py   (writes brand/foxy/readme-banner.png)
"""
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter, ImageFont

ROOT = Path(__file__).resolve().parents[1]
W, H, SS = 1280, 420, 2  # final size and supersampling factor
FONTS = Path("C:/Windows/Fonts")


def gradient(w, h):
    top, bottom = (20, 22, 30), (12, 13, 18)
    img = Image.new("RGB", (w, h))
    d = ImageDraw.Draw(img)
    for y in range(h):
        t = y / (h - 1)
        d.line([(0, y), (w, y)], fill=tuple(round(a + (b - a) * t) for a, b in zip(top, bottom)))
    # A soft orange glow where Foxy lives.
    glow = Image.new("L", (w, h), 0)
    ImageDraw.Draw(glow).ellipse([w * 0.62, -h * 0.3, w * 1.25, h * 1.3], fill=70)
    glow = glow.filter(ImageFilter.GaussianBlur(w // 10))
    img.paste(Image.new("RGB", (w, h), (255, 120, 20)), (0, 0), glow)
    return img


def cursor(scale):
    """The approved stemless arrowhead (brand/foxy/cursor.svg), drawn as a polygon."""
    pts = [(3.6, 3.2), (26.4, 12.1), (26.3, 14.2), (16.4, 16.6), (13.9, 26.4), (11.8, 26.5), (3, 4)]
    size = int(32 * scale)
    layer = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    d = ImageDraw.Draw(layer)
    poly = [(x * scale, y * scale) for x, y in pts]
    shadow = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    ImageDraw.Draw(shadow).polygon([(x, y + 1.2 * scale) for x, y in poly], fill=(26, 13, 4, 140))
    shadow = shadow.filter(ImageFilter.GaussianBlur(1.2 * scale))
    d.polygon(poly, fill=(255, 255, 255, 255))  # white rim
    inner = [(3.6 + (x - 3.6) * 0.86 + 1.2, 3.2 + (y - 3.2) * 0.86 + 1.2) for x, y in pts]
    grad = Image.new("RGBA", (size, size))
    gd = ImageDraw.Draw(grad)
    for i in range(size * 2):
        t = i / (size * 2)
        c = (255, 192, 106) if t < 0.0 else tuple(
            round(a + (b - a) * min(1, t * 2)) if t < 0.5 else round(b + (c2 - b) * (t - 0.5) * 2)
            for a, b, c2 in zip((255, 192, 106), (255, 138, 31), (240, 90, 0))
        )
        gd.line([(i, 0), (0, i)], fill=c + (255,))
    mask = Image.new("L", (size, size), 0)
    ImageDraw.Draw(mask).polygon([(x * scale, y * scale) for x, y in inner], fill=255)
    layer.paste(grad, (0, 0), mask)
    return Image.alpha_composite(shadow, layer)


def main():
    w, h = W * SS, H * SS
    img = gradient(w, h).convert("RGBA")

    # Foxy, flush with the right edge and partly off-screen: never fully visible.
    fox = Image.open(ROOT / "poses" / "right-peek.png").convert("RGBA")
    fh = int(h * 0.92)
    fox = fox.resize((int(fox.width * fh / fox.height), fh), Image.LANCZOS)
    img.alpha_composite(fox, (w - fox.width, h - fh))

    d = ImageDraw.Draw(img)
    title = ImageFont.truetype(str(FONTS / "segoeuib.ttf"), 150 * SS)
    tag = ImageFont.truetype(str(FONTS / "segoeuisl.ttf"), 34 * SS)
    small = ImageFont.truetype(str(FONTS / "seguisb.ttf"), 22 * SS)
    x0 = 84 * SS
    d.text((x0, 58 * SS), "Foxy", font=title, fill=(247, 245, 240))
    d.text((x0 + 6 * SS, 248 * SS), "Uses your Windows PC like a person, with any AI model.", font=tag, fill=(214, 210, 202))
    pills = ["One native exe", "Sees, clicks, types", "Talk or type", "Any model"]
    px = x0 + 6 * SS
    layer = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    ld = ImageDraw.Draw(layer)
    for p in pills:
        tw = d.textlength(p, font=small)
        ld.rounded_rectangle([px, 318 * SS, px + tw + 32 * SS, 358 * SS], radius=20 * SS, fill=(255, 138, 31, 34), outline=(255, 138, 31, 200), width=2 * SS)
        ld.text((px + 16 * SS, 322 * SS), p, font=small, fill=(255, 200, 150, 255))
        px += tw + 46 * SS
    img.alpha_composite(layer)

    # Foxy's orange cursor, mid-move toward the title.
    cur = cursor(2.2 * SS)
    img.alpha_composite(cur, (int(w * 0.555), int(h * 0.36)))

    out = img.resize((W, H), Image.LANCZOS).convert("RGB")
    out.save(ROOT / "readme-banner.png", optimize=True)
    print("wrote", ROOT / "readme-banner.png")


if __name__ == "__main__":
    main()
