"""Build the RSC icon assets from the rendered SVG PNGs.

Inputs (produced by headless Edge from the SVG files in this folder):
  _r_rec.png, _r_keys.png, _r_glow.png   (512x512 RGBA)

Outputs:
  rec.png, rec_new.png, keys_icon.png, glow_icon.png  (PNG previews)
  rsc.ico                                              (multi-size exe icon)
  icon_app.bgra, icon_keys.bgra, icon_keys_dim.bgra,
  icon_glow.bgra, icon_glow_dim.bgra                   (raw premultiplied BGRA 128px)
"""
import os
from PIL import Image

ASSETS = os.path.dirname(os.path.abspath(__file__)) + r"\..\assets"
ASSETS = os.path.abspath(ASSETS)
SIZE = 128

def premul_bgra(im):
    im = im.convert("RGBA")
    px = im.load()
    out = bytearray()
    for y in range(im.height):
        for x in range(im.width):
            r, g, b, a = px[x, y]
            out += bytes((b * a // 255, g * a // 255, r * a // 255, a))
    return bytes(out)

def dim(im, factor=0.32):
    im = im.convert("RGBA")
    r, g, b, a = im.split()
    a = a.point(lambda v: int(v * factor))
    return Image.merge("RGBA", (r, g, b, a))

def main():
    rec = Image.open(os.path.join(ASSETS, "_r_rec.png")).convert("RGBA")
    keys = Image.open(os.path.join(ASSETS, "_r_keys.png")).convert("RGBA")
    glow = Image.open(os.path.join(ASSETS, "_r_glow.png")).convert("RGBA")

    # PNG previews matching the SVGs
    rec.save(os.path.join(ASSETS, "rec.png"))
    rec.resize((256, 256), Image.LANCZOS).save(os.path.join(ASSETS, "rec_new.png"))
    keys.resize((128, 128), Image.LANCZOS).save(os.path.join(ASSETS, "keys_icon.png"))
    glow.resize((128, 128), Image.LANCZOS).save(os.path.join(ASSETS, "glow_icon.png"))

    # multi-size exe icon
    base = rec.resize((256, 256), Image.LANCZOS)
    base.save(os.path.join(ASSETS, "rsc.ico"), format="ICO",
              sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)])

    # raw BGRA for the toolbar buttons
    def small(im):
        return im.resize((SIZE, SIZE), Image.LANCZOS)

    for name, im in (("icon_app", rec), ("icon_keys", keys), ("icon_glow", glow)):
        s = small(im)
        with open(os.path.join(ASSETS, name + ".bgra"), "wb") as f:
            f.write(premul_bgra(s))
        with open(os.path.join(ASSETS, name + "_dim.bgra"), "wb") as f:
            f.write(premul_bgra(dim(s)))
    print("assets written")

if __name__ == "__main__":
    main()
