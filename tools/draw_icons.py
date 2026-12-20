"""Render the three SVG icons as ICO/PNG using Pillow primitives."""
from PIL import Image, ImageDraw
import os, struct

ASSETS = r"E:\Desktop\DSH\rec\assets"

def draw_rec(size):
    """App icon: screen frame + star + red record button."""
    s = size
    img = Image.new("RGBA", (s, s), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    k = s / 512.0

    # Corner brackets (teal)
    teal = (14, 165, 164, 242)
    sw = max(2, int(10 * k))
    # Top-left
    d.line([(64*k, 160*k), (64*k, 104*k)], fill=teal, width=sw)
    d.line([(64*k, 104*k), (80*k, 104*k)], fill=teal, width=sw)
    d.arc([64*k, 88*k, 144*k, 144*k], 180, 270, fill=teal, width=sw)
    # Top-right
    d.line([(448*k, 160*k), (448*k, 104*k)], fill=teal, width=sw)
    d.line([(448*k, 104*k), (432*k, 104*k)], fill=teal, width=sw)
    d.arc([368*k, 88*k, 448*k, 144*k], 270, 360, fill=teal, width=sw)
    # Bottom-left
    d.line([(64*k, 304*k), (64*k, 360*k)], fill=teal, width=sw)
    d.line([(64*k, 360*k), (80*k, 360*k)], fill=teal, width=sw)
    d.arc([64*k, 344*k, 144*k, 400*k], 90, 180, fill=teal, width=sw)
    # Bottom-right
    d.line([(448*k, 304*k), (448*k, 360*k)], fill=teal, width=sw)
    d.line([(448*k, 360*k), (432*k, 360*k)], fill=teal, width=sw)
    d.arc([368*k, 344*k, 448*k, 400*k], 0, 90, fill=teal, width=sw)

    # Screen rect (white to light blue gradient)
    rx, ry, rw, rh = 96*k, 120*k, 320*k, 220*k
    rr = int(30 * k)
    for i in range(int(rw)):
        t = i / rw
        c = (int(255 + (220-255)*t), int(255 + (231-255)*t), int(255 + (255-255)*t), 255)
        d.line([(rx+i, ry), (rx+i, ry+rh)], fill=c)
    # Clip to rounded rect
    mask = Image.new("L", (s, s), 0)
    md = ImageDraw.Draw(mask)
    md.rounded_rectangle([rx, ry, rx+rw, ry+rh], radius=rr, fill=255)
    img.paste(Image.new("RGBA", (s, s), (27, 42, 74, 255)), (0, 0), mask)  # border
    # Actually draw border
    d.rounded_rectangle([rx, ry, rx+rw, ry+rh], radius=rr, outline=(27, 42, 74, 255), width=sw)

    # Star shape (simplified)
    star_cx, star_cy = 198*k, 228*k
    star_pts = [
        (198, 186), (198, 270), (222, 248), (240, 286), (258, 278),
        (240, 242), (272, 240), (198, 186)
    ]
    d.polygon([(x*k, y*k) for x, y in star_pts], fill=(27, 31, 59, 255))

    # Blue dots
    blue = (107, 140, 255, 230)
    for dx in [128, 152, 176]:
        d.rounded_rectangle([dx*k, 306*k, (dx+14)*k, 314*k], radius=4*k, fill=blue)

    # Red record button
    rcx, rcy, rrad = 392*k, 316*k, 48*k
    d.ellipse([rcx-rrad, rcy-rrad, rcx+rrad, rcy+rrad], fill=(217, 4, 41, 255), outline=(255, 255, 255, 255), width=max(2, int(10*k)))

    return img

def draw_keys(size):
    """Keyboard recorder icon."""
    s = size
    img = Image.new("RGBA", (s, s), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    k = s / 512.0

    # Keyboard body
    kx, ky, kw, kh = 96*k, 180*k, 320*k, 190*k
    d.rounded_rectangle([kx, ky, kx+kw, ky+kh], radius=int(38*k), outline=(27, 42, 74, 255), width=max(2, int(10*k)))
    # Fill with light gradient
    for i in range(int(kw)):
        t = i / kw
        c = (int(255 + (220-255)*t), int(255 + (231-255)*t), 255, 255)
        d.line([(kx+i, ky+2), (kx+i, ky+kh-2)], fill=c)

    # Key caps (light blue)
    keyblue = (159, 182, 255, 255)
    keys = [
        # Row 1
        (132,214,32,26), (176,214,32,26), (220,214,32,26), (264,214,32,26), (308,214,32,26), (352,214,32,26),
        # Row 2
        (132,254,32,26), (176,254,32,26), (264,254,32,26), (308,254,32,26), (352,254,32,26),
        # Row 3
        (132,294,32,26), (176,294,32,26), (220,294,32,26), (264,294,80,26), (356,294,28,26),
    ]
    for kx2, ky2, kw2, kh2 in keys:
        d.rounded_rectangle([kx2*k, ky2*k, (kx2+kw2)*k, (ky2+kh2)*k], radius=int(7*k), fill=keyblue)

    # Highlighted key (red)
    d.rounded_rectangle([220*k, 258*k, 252*k, 280*k], radius=int(7*k), fill=(217, 4, 41, 255), outline=(255, 255, 255, 255), width=max(1, int(4*k)))

    # Ripple circles
    d.ellipse([(236-28)*k, (269-28)*k, (236+28)*k, (269+28)*k], outline=(217, 4, 41, 89), width=max(1, int(5*k)))
    d.ellipse([(236-42)*k, (269-42)*k, (236+42)*k, (269+42)*k], outline=(217, 4, 41, 41), width=max(1, int(4*k)))

    # Log card (top-right)
    d.rounded_rectangle([326*k, 78*k, 420*k, 152*k], radius=int(18*k), fill=(255, 255, 255, 255), outline=(27, 42, 74, 255), width=max(1, int(8*k)))
    d.ellipse([(350-8)*k, (104-8)*k, (350+8)*k, (104+8)*k], fill=(217, 4, 41, 255))
    d.rounded_rectangle([366*k, 99*k, 398*k, 108*k], radius=int(4.5*k), fill=(159, 182, 255, 255))
    d.rounded_rectangle([350*k, 126*k, 398*k, 135*k], radius=int(4.5*k), fill=(201, 216, 255, 255))

    return img

def draw_glow(size):
    """Cursor-click-highlight icon."""
    s = size
    img = Image.new("RGBA", (s, s), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    k = s / 512.0

    # Halo (radial gradient)
    halo = Image.new("RGBA", (s, s), (0, 0, 0, 0))
    hd = ImageDraw.Draw(halo)
    for r in range(int(170*k), 0, -1):
        t = r / (170*k)
        alpha = int((1 - t) * 0.55 * 255)
        c = (255, 230, 109, alpha)
        hd.ellipse([int(280*k-r), int(260*k-r), int(280*k+r), int(260*k+r)], fill=c)
    img = Image.alpha_composite(img, halo)

    # Ripple circles
    for r, a, w in [(34, 230, 8), (58, 115, 6), (84, 51, 4)]:
        d.ellipse([(240-r)*k, (160-r)*k, (240+r)*k, (160+r)*k], outline=(255, 92, 122, a), width=max(1, int(w*k)))

    # Star burst
    star_pts = [(240,112),(248,148),(284,156),(248,164),(240,200),(232,164),(196,156),(232,148)]
    d.polygon([(x*k, y*k) for x, y in star_pts], fill=(255, 209, 102, 242))

    # Cursor arrow
    cursor_pts = [(240,160),(240,340),(286,292),(318,366),(356,350),(324,278),(390,272)]
    d.polygon([(x*k, y*k) for x, y in cursor_pts], fill=(255, 255, 255, 255), outline=(27, 42, 74, 255))
    # Thick outline
    d.polygon([(x*k, y*k) for x, y in cursor_pts], outline=(27, 42, 74, 255))

    # Click point (red dot)
    d.ellipse([(240-10)*k, (160-10)*k, (240+10)*k, (160+10)*k], fill=(217, 4, 41, 255), outline=(255, 255, 255, 255), width=max(1, int(4*k)))

    return img

def save_ico(path, variants):
    payload = bytearray(); entries = b""; cur = 6 + 16 * len(variants)
    for size, img in variants:
        img = img.resize((size, size), Image.LANCZOS)
        data = img.tobytes()  # RGBA
        rb = (size + 3) // 4 * 4
        mask = b"\x00" * (rb * size)
        payload += data + mask
        w = size if size < 256 else 0
        entries += struct.pack("<BBBBHHII", w, w, 0, 0, 1, 32, cur, len(data) + len(mask))
        cur += len(data) + len(mask)
    with open(path, "wb") as f:
        f.write(struct.pack("<HHH", 0, 1, len(variants)) + entries + bytes(payload))

# Generate icons
sizes = [16, 24, 32, 48, 64, 128, 256]

# App icon
variants = [(s, draw_rec(s)) for s in sizes]
save_ico(os.path.join(ASSETS, "rec_new.ico"), variants)
print("rec_new.ico done")

# Keys button icon (PNG)
keys_img = draw_keys(48)
keys_img.save(os.path.join(ASSETS, "keys_icon.png"))
print("keys_icon.png done")

# Glow button icon (PNG)
glow_img = draw_glow(48)
glow_img.save(os.path.join(ASSETS, "glow_icon.png"))
print("glow_icon.png done")

print("All icons generated")
