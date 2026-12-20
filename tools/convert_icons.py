"""Convert SVG files to ICO/PNG for use as app and button icons."""
import subprocess, os, sys

assets = r"E:\Desktop\DSH\rec\assets"

# Check if inkscape is available
try:
    r = subprocess.run(["inkscape", "--version"], capture_output=True, text=True, timeout=5)
    print(f"Inkscape: {r.stdout.strip()}")
    has_inkscape = True
except:
    has_inkscape = False
    print("No Inkscape")

# Check if cairosvg is available
try:
    import cairosvg
    has_cairosvg = True
    print("cairosvg available")
except:
    has_cairosvg = False
    print("No cairosvg")

# Check if svglib + reportlab available  
try:
    from svglib.svglib import svg2rlg
    from reportlab.graphics import renderPM
    has_svglib = True
    print("svglib available")
except:
    has_svglib = False
    print("No svglib")

# Check rsvg-convert
try:
    r = subprocess.run(["rsvg-convert", "--version"], capture_output=True, text=True, timeout=5)
    print(f"rsvg-convert: {r.stdout.strip()}")
    has_rsvg = True
except:
    has_rsvg = False
    print("No rsvg-convert")

# Use whatever is available
svgs = {
    "rec.svg": ("rec_new.ico", [16, 32, 48, 64, 128, 256]),
    "Keyboard Recorder.svg": ("keys_icon.png", [48]),
    "cursor-click-highlight.svg": ("glow_icon.png", [48]),
}

for svg_name, (out_name, sizes) in svgs.items():
    svg_path = os.path.join(assets, svg_name)
    if not os.path.exists(svg_path):
        print(f"MISSING: {svg_path}")
        continue
    
    if has_inkscape:
        if out_name.endswith(".ico"):
            # Inkscape can export to various sizes; for ICO we need to combine
            # Export each size as PNG then combine with Pillow
            from PIL import Image
            imgs = []
            for sz in sizes:
                png_path = os.path.join(assets, f"_tmp_{sz}.png")
                subprocess.run(["inkscape", svg_path, "--export-type=png", f"--export-width={sz}", f"--export-height={sz}", "-o", png_path], check=True, capture_output=True)
                imgs.append(Image.open(png_path))
                os.remove(png_path)
            ico_path = os.path.join(assets, out_name)
            imgs[0].save(ico_path, format="ICO", sizes=[(i.width, i.height) for i in imgs], append_images=imgs[1:])
            print(f"Saved {out_name}")
        else:
            out_path = os.path.join(assets, out_name)
            sz = sizes[0]
            subprocess.run(["inkscape", svg_path, "--export-type=png", f"--export-width={sz}", f"--export-height={sz}", "-o", out_path], check=True, capture_output=True)
            print(f"Saved {out_name}")
    elif has_cairosvg:
        if out_name.endswith(".ico"):
            from PIL import Image
            imgs = []
            for sz in sizes:
                png_path = os.path.join(assets, f"_tmp_{sz}.png")
                cairosvg.svg2png(url=svg_path, write_to=png_path, output_width=sz, output_height=sz)
                imgs.append(Image.open(png_path))
                os.remove(png_path)
            ico_path = os.path.join(assets, out_name)
            imgs[0].save(ico_path, format="ICO", sizes=[(i.width, i.height) for i in imgs], append_images=imgs[1:])
            print(f"Saved {out_name}")
        else:
            out_path = os.path.join(assets, out_name)
            sz = sizes[0]
            cairosvg.svg2png(url=svg_path, write_to=out_path, output_width=sz, output_height=sz)
            print(f"Saved {out_name}")
    elif has_svglib:
        from PIL import Image
        if out_name.endswith(".ico"):
            imgs = []
            for sz in sizes:
                png_path = os.path.join(assets, f"_tmp_{sz}.png")
                drawing = svg2rlg(svg_path)
                renderPM.drawToFile(drawing, png_path, fmt="PNG", dpi=sz*96/72)
                imgs.append(Image.open(png_path))
                os.remove(png_path)
            ico_path = os.path.join(assets, out_name)
            imgs[0].save(ico_path, format="ICO", sizes=[(i.width, i.height) for i in imgs], append_images=imgs[1:])
            print(f"Saved {out_name}")
        else:
            out_path = os.path.join(assets, out_name)
            drawing = svg2rlg(svg_path)
            renderPM.drawToFile(drawing, out_path, fmt="PNG", dpi=sizes[0]*96/72)
            print(f"Saved {out_name}")
    else:
        print(f"Cannot convert {svg_name} - no SVG renderer available")

print("Done")
