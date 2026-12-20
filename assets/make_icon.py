# Generates assets/tasksched.ico (and a 256 px PNG) from scratch with Pillow.
# Original artwork: a wall clock with a silver bezel, a Rust-orange quarter
# (the scheduled span) and an "rs" mark. Nothing is copied from Windows icons.
# Usage: python3 assets/make_icon.py assets/tasksched
# The "rs" uses Alfa Slab One (SIL OFL 1.1, assets/fonts/), the Rust website's
# display face, in Rust orange #D34516.
import math
import os
import sys

from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageFont

FONT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fonts", "AlfaSlabOne-Regular.ttf")
S = 1024  # supersampled canvas
INK = (34, 48, 62, 255)
RUST = (211, 69, 22)  # #D34516


def disc(r, cx=S / 2, cy=S / 2):
    m = Image.new("L", (S, S), 0)
    ImageDraw.Draw(m).ellipse([cx - r, cy - r, cx + r, cy + r], fill=255)
    return m


def gradient(c1, c2, angle_deg):
    """Linear gradient across the canvas, c1 at the start of the direction."""
    a = math.radians(angle_deg)
    dx, dy = math.cos(a), math.sin(a)
    g = Image.linear_gradient("L").resize((S, S))  # top black -> bottom white
    g = g.rotate(-math.degrees(math.atan2(dx, dy)), resample=Image.BICUBIC, expand=False, fillcolor=128)
    return Image.composite(Image.new("RGBA", (S, S), c2), Image.new("RGBA", (S, S), c1), g)


def render(size):
    small = size <= 24
    im = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    R_out = 0.47 * S if size >= 48 else 0.49 * S
    R_face = R_out * (0.86 if not small else 0.80)

    # soft shadow
    if size >= 48:
        sh = disc(R_out, S / 2 + 0.012 * S, S / 2 + 0.022 * S).filter(ImageFilter.GaussianBlur(0.02 * S))
        im.paste((0, 0, 0, 70), mask=sh)

    # silver bezel: light top-left to dark bottom-right, with a darker inner lip
    bez = gradient((250, 251, 252, 255), (128, 134, 142, 255), 45)
    im.paste(bez, mask=disc(R_out))
    lip = gradient((110, 116, 124, 255), (236, 238, 240, 255), 45)
    im.paste(lip, mask=disc(R_face + 0.022 * S))

    # face: near-white at the top to a cool pale grey-blue at the bottom
    face = gradient((255, 255, 255, 255), (214, 223, 231, 255), 90)
    im.paste(face, mask=disc(R_face))

    # the scheduled quarter, 12 to 3, in Rust orange
    w = Image.new("L", (S, S), 0)
    ImageDraw.Draw(w).pieslice([S / 2 - R_face, S / 2 - R_face, S / 2 + R_face, S / 2 + R_face], -90, 0, fill=255)
    wedge = gradient((226, 104, 60, 255), RUST + (255,), 45)
    im.paste(Image.blend(im, wedge, 0.80 if not small else 0.92), mask=w)

    c = S / 2
    # glass highlight over the top of the face
    if size >= 32:
        hl = Image.new("L", (S, S), 0)
        ImageDraw.Draw(hl).ellipse([c - R_face * 0.9, c - R_face * 0.98, c + R_face * 0.9, c + R_face * 0.15], fill=60)
        hl = ImageChops.multiply(hl, disc(R_face)).filter(ImageFilter.GaussianBlur(0.01 * S))
        im.paste((255, 255, 255, 255), mask=ImageChops.multiply(hl, im.getchannel("A")))

    d = ImageDraw.Draw(im)
    # ticks
    if size >= 32:
        n = 12 if size >= 48 else 4
        for i in range(n):
            a = math.radians(i * 360 / n - 90)
            major = i % (n // 4) == 0
            r1 = R_face * (0.74 if major else 0.80)
            r2 = R_face * 0.90
            d.line([c + r1 * math.cos(a), c + r1 * math.sin(a), c + r2 * math.cos(a), c + r2 * math.sin(a)],
                   fill=INK, width=int(S * (0.022 if major else 0.014)))

    # "rs" on the lower face, larger at small sizes so it stays legible
    if size:
        f = ImageFont.truetype(FONT, int(R_face * (0.58 if size >= 48 else 0.74 if size >= 32 else 1.0)))
        # centre the lowercase letters by their ink, not the font's line box
        x0, y0, x1, y1 = d.textbbox((0, 0), "rs", font=f, anchor="ls")
        tx, ty = c, c + R_face * (0.43 if not small else 0.50)
        d.text((tx - (x0 + x1) / 2, ty - (y0 + y1) / 2), "rs", font=f, fill=RUST + (255,), anchor="ls")

    # hands at 3 o'clock: minute to 12, hour to 3
    hw = int(S * (0.075 if small else 0.034 if size < 48 else 0.026))
    d.line([c, c, c, c - R_face * (0.82 if not small else 0.70)], fill=INK, width=hw)
    d.line([c, c, c + R_face * (0.58 if not small else 0.55), c], fill=INK, width=int(hw * 1.15))
    cap = hw * 0.9
    d.ellipse([c - cap, c - cap, c + cap, c + cap], fill=INK)

    # thin dark outline so the bezel holds up on light backgrounds
    d.ellipse([c - R_out, c - R_out, c + R_out, c + R_out], outline=(96, 102, 110, 255),
              width=max(int(S * (0.03 if small else 0.008)), 1))
    return im.resize((size, size), Image.LANCZOS)


sizes = [16, 20, 24, 32, 40, 48, 64, 72, 80, 96, 128, 256]
imgs = [render(s) for s in sizes]
out = sys.argv[1]
imgs[-1].save(out + ".ico", format="ICO", sizes=[(s, s) for s in sizes], append_images=imgs[:-1])
imgs[-1].save(out + "-256.png")
