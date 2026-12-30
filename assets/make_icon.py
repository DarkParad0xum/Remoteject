"""Remoteject-Symbol zeichnen: blauer abgerundeter Kasten, zwei überlappende Monitore.

Aufruf: python -I make_icon.py <zielordner>
Schreibt remoteject.png (256 px) und remoteject.ico (16, 20, 24, 32, 40, 48, 64, 128, 256),
dazu vorschau.png mit allen Größen auf hellem und dunklem Grund (nicht im Repo).
Gezeichnet wird je Größe mit 8-fachem Überabtasten, kleine Größen mit dickeren Rahmen.
"""
import sys
from PIL import Image, ImageDraw

out = sys.argv[1]


def lerp(a, b, t):
    return tuple(int(a[i] + (b[i] - a[i]) * t) for i in range(3))


def draw(size):
    ss = 8
    S = size * ss
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    # Hintergrund: Verlauf von hellem zu dunklem Blau, abgerundet
    top, bottom = (58, 140, 230), (18, 78, 170)
    grad = Image.new("RGBA", (S, S))
    gd = ImageDraw.Draw(grad)
    for y in range(S):
        gd.line([(0, y), (S, y)], fill=lerp(top, bottom, y / S) + (255,))
    mask = Image.new("L", (S, S), 0)
    pad = int(S * 0.04)
    ImageDraw.Draw(mask).rounded_rectangle([pad, pad, S - pad, S - pad], radius=int(S * 0.2), fill=255)
    img.paste(grad, (0, 0), mask)
    d = ImageDraw.Draw(img)

    small = size <= 24
    frame = S * (0.07 if small else 0.05)  # Rahmenbreite des Monitors
    dark = (24, 36, 60, 255)

    def monitor(x0, y0, w, h, screen, stand):
        # Rahmen, Bildfläche, bei großen Größen Fuß
        r = S * 0.03
        d.rounded_rectangle([x0, y0, x0 + w, y0 + h], radius=r, fill=dark)
        d.rectangle([x0 + frame, y0 + frame, x0 + w - frame, y0 + h - frame], fill=screen)
        if stand:
            cx = x0 + w / 2
            d.rectangle([cx - S * 0.03, y0 + h, cx + S * 0.03, y0 + h + S * 0.06], fill=dark)
            d.rounded_rectangle([cx - S * 0.10, y0 + h + S * 0.05, cx + S * 0.10, y0 + h + S * 0.09], radius=S * 0.02, fill=dark)

    # Hinten links oben weiß, vorne rechts unten orange
    monitor(S * 0.13, S * 0.17, S * 0.50, S * 0.38, (255, 255, 255, 255), False)
    monitor(S * 0.37, S * 0.38, S * 0.50, S * 0.38, (255, 170, 40, 255), not small)
    return img.resize((size, size), Image.LANCZOS)


sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
imgs = [draw(s) for s in sizes]
imgs[-1].save(f"{out}/remoteject.png")
imgs[-1].save(f"{out}/remoteject.ico", sizes=[(s, s) for s in sizes], append_images=imgs[:-1])
# Vorschau: alle Größen nebeneinander auf hellem und dunklem Grund
W = sum(sizes) + 10 * len(sizes) + 10
prev = Image.new("RGBA", (W, 2 * 270), (255, 255, 255, 255))
ImageDraw.Draw(prev).rectangle([0, 270, W, 540], fill=(32, 32, 32, 255))
x = 10
for s, im in zip(sizes, imgs):
    prev.paste(im, (x, 10), im)
    prev.paste(im, (x, 280), im)
    x += s + 10
prev.save(f"{out}/vorschau.png")
print("ok")
