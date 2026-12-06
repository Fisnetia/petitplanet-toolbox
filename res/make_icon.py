"""从 icon.png 生成 app.ico，需要 Pillow。

  --import 图片    去除杂点并裁成正方形，保存为 icon.png
  --preview 图片   输出各尺寸预览
"""
import argparse
import io
import struct
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

HERE = Path(__file__).resolve().parent
SIZES = (16, 20, 24, 32, 40, 48, 64, 256)
OUTLINE = (58, 101, 173)


def largest_piece(im):
    """只保留最大的一块，裁成正方形。"""
    mask = im.getchannel("A").point(lambda v: 255 if v > 60 else 0)
    best, best_n = None, 0
    px = mask.load()
    for y in range(0, im.height, 8):
        for x in range(0, im.width, 8):
            if px[x, y] == 255:
                before = mask.histogram()[128]
                ImageDraw.floodfill(mask, (x, y), 128)
                n = mask.histogram()[128] - before
                piece = mask.point(lambda v: 255 if v == 128 else 0)
                mask = mask.point(lambda v: 0 if v == 128 else v)
                px = mask.load()
                if n > best_n:
                    best, best_n = piece, n
    # 保留抗锯齿边缘
    keep = best.filter(ImageFilter.MaxFilter(7))
    alpha = Image.composite(im.getchannel("A"), Image.new("L", im.size, 0), keep)
    alpha = alpha.point(lambda v: 255 if v >= 250 else v)
    im = im.copy()
    im.putalpha(alpha)
    im = im.crop(best.getbbox())
    side = round(max(im.size) * 1.03)
    out = Image.new("RGBA", (side, side), (0, 0, 0, 0))
    out.paste(im, ((side - im.width) // 2, (side - im.height) // 2))
    return out.resize((768, 768), Image.LANCZOS)


def at(src, n):
    if n >= 48:
        return src.resize((n, n), Image.LANCZOS)
    # 小尺寸下描边不足一像素，沿轮廓补 0.9 像素
    k = 16
    big = src.resize((n * k, n * k), Image.LANCZOS)
    inner = big.getchannel("A").point(lambda v: 255 if v > 127 else 0)
    for _ in range(round(0.9 * k)):
        inner = inner.filter(ImageFilter.MinFilter(3))
    inner = inner.filter(ImageFilter.GaussianBlur(k * 0.45)).point(lambda v: 255 if v > 140 else 0)
    line = Image.new("RGBA", big.size, OUTLINE + (255,))
    line.putalpha(big.getchannel("A"))
    return Image.composite(big, line, inner).resize((n, n), Image.BOX)


def bmp_entry(im):
    n = im.width
    row = (n + 31) // 32 * 4
    head = struct.pack("<iiihhiiiiii", 40, n, n * 2, 1, 32, 0, n * n * 4 + row * n, 0, 0, 0, 0)
    return head + im.transpose(Image.FLIP_TOP_BOTTOM).tobytes("raw", "BGRA") + bytes(row * n)


def write_ico(src, path):
    data = []
    for n in SIZES:
        im = at(src, n)
        if n == 256:
            b = io.BytesIO()
            im.save(b, "PNG", optimize=True)
            data.append(b.getvalue())
        else:
            data.append(bmp_entry(im))
    off = 6 + 16 * len(SIZES)
    out = struct.pack("<hhh", 0, 1, len(SIZES))
    for n, d in zip(SIZES, data):
        out += struct.pack("<BBBBhhii", n % 256, n % 256, 0, 0, 1, 32, len(d), off)
        off += len(d)
    path.write_bytes(out + b"".join(data))


def preview(src, path):
    img = Image.new("RGB", (760, 300), (243, 243, 243))
    ImageDraw.Draw(img).rectangle((0, 150, 760, 300), fill=(32, 32, 32))
    for y in (0, 150):
        x = 12
        for n in (128, 64, 48, 32, 24, 20, 16):
            im = at(src, n)
            img.paste(im, (x, y + 75 - n // 2), im)
            x += n + 14
        for n in (24, 16):
            im = at(src, n).resize((n * 6, n * 6), Image.NEAREST)
            img.paste(im, (x, y + 75 - n * 3), im)
            x += n * 6 + 10
    img.save(path)


p = argparse.ArgumentParser()
p.add_argument("--import", dest="source")
p.add_argument("--preview")
a = p.parse_args()
if a.source:
    largest_piece(Image.open(a.source).convert("RGBA")).save(HERE / "icon.png", optimize=True)
src = Image.open(HERE / "icon.png").convert("RGBA")
write_ico(src, HERE / "app.ico")
if a.preview:
    preview(src, a.preview)
print("app.ico", (HERE / "app.ico").stat().st_size, "bytes, sizes", SIZES)
