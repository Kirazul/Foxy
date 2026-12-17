"""Exports Foxy's poses as the small WebP files embedded in the exe.

    python brand/foxy/tools/export.py

Reads brand/foxy/poses/*.png and writes crates/foxy-face/assets/poses/*.webp at 560 px tall
(lossy colour at high quality, lossless alpha), which keeps all poses together around 1–2 MB."""
import pathlib

from PIL import Image

ROOT = pathlib.Path(__file__).resolve().parents[3]
SRC = ROOT / "brand/foxy/poses"
OUT = ROOT / "crates/foxy-face/assets/poses"
HEIGHT = 560
SCALE = HEIGHT / 664  # the edge sheets are ~664 px tall; keep every pose at the same scale


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    total = 0
    for src in sorted(SRC.glob("*.png")):
        if src.stem == "hero":
            continue
        im = Image.open(src).convert("RGBA")
        size = (max(1, round(im.width * SCALE)), max(1, round(im.height * SCALE)))
        im = im.resize(size, Image.LANCZOS)
        dst = OUT / f"{src.stem}.webp"
        im.save(dst, "WEBP", quality=92, alpha_quality=100, method=6)
        total += dst.stat().st_size
        print(f"{dst.name:22} {size[0]}x{size[1]}  {dst.stat().st_size // 1024} KB")
    print(f"total {total // 1024} KB")


if __name__ == "__main__":
    main()
