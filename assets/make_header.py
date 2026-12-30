# Draws the README header (docs/images/header-light.svg and header-dark.svg): the app icon as vector shapes, same
# design as make_icon.py at 256 px, next to the name. Text becomes outlines, because GitHub shows no web fonts.
# Usage: python3 assets/make_header.py <Inter Bold font file>    (needs fonttools; the name is set in Inter, SIL OFL)
import math
import os
import sys

from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen
from fontTools.ttLib import TTFont

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "..", "docs", "images")
INK = "#22303e"


def outline(path, text, size, x, y, center=False):
    """`text` as SVG path data with its baseline at (x, y); returns (data, end x)."""
    font = TTFont(path)
    glyphs, cmap, hmtx = font.getGlyphSet(), font.getBestCmap(), font["hmtx"]
    k = size / font["head"].unitsPerEm
    names = [cmap[ord(c)] for c in text]
    if center:
        x -= sum(hmtx[n][0] for n in names) * k / 2
    pen = SVGPathPen(glyphs, ntos=lambda v: f"{v:.1f}".rstrip("0").rstrip("."))
    for n in names:
        glyphs[n].draw(TransformPen(pen, (k, 0, 0, -k, x, y)))
        x += hmtx[n][0] * k
    return pen.getCommands(), x


def icon():
    c, r_out, r_face = 128, 0.47 * 256, 0.47 * 256 * 0.86
    ticks = []
    for i in range(12):
        a = math.radians(i * 30 - 90)
        major = i % 3 == 0
        r1, r2 = r_face * (0.74 if major else 0.80), r_face * 0.90
        ticks.append(
            f'<path d="M{c + r1 * math.cos(a):.1f} {c + r1 * math.sin(a):.1f}L{c + r2 * math.cos(a):.1f} '
            f'{c + r2 * math.sin(a):.1f}" stroke-width="{5.6 if major else 3.6}"/>'
        )
    rs, _ = outline(os.path.join(HERE, "fonts", "AlfaSlabOne-Regular.ttf"), "rs", r_face * 0.58, c, 180, center=True)
    return f"""<defs>
<linearGradient id="bezel" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#fafbfc"/><stop offset="1" stop-color="#80868e"/></linearGradient>
<linearGradient id="lip" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#6e747c"/><stop offset="1" stop-color="#eceef0"/></linearGradient>
<linearGradient id="face" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#ffffff"/><stop offset="1" stop-color="#d6dfe7"/></linearGradient>
<linearGradient id="span" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#f0a386"/><stop offset="1" stop-color="#e2683c"/></linearGradient>
</defs>
<circle cx="{c}" cy="{c}" r="{r_out:.1f}" fill="url(#bezel)" stroke="#60666e" stroke-width="2"/>
<circle cx="{c}" cy="{c}" r="{r_face + 5.6:.1f}" fill="url(#lip)"/>
<circle cx="{c}" cy="{c}" r="{r_face:.1f}" fill="url(#face)"/>
<path d="M{c} {c}V{c - r_face:.1f}A{r_face:.1f} {r_face:.1f} 0 0 1 {c + r_face:.1f} {c}Z" fill="url(#span)"/>
<g stroke="{INK}">{''.join(ticks)}</g>
<path d="{rs}" fill="#D34516"/>
<g stroke="{INK}" stroke-linecap="round"><path d="M{c} {c}V{c - r_face * 0.82:.1f}" stroke-width="6.6"/><path d="M{c} {c}H{c + r_face * 0.58:.1f}" stroke-width="7.6"/></g>
<circle cx="{c}" cy="{c}" r="6" fill="{INK}"/>"""


for theme, color in (("light", "#1f2328"), ("dark", "#f0f6fc")):
    name, end = outline(sys.argv[1], "tasksched", 84, 186, 110)
    suffix, end = outline(sys.argv[1], "-rs", 84, end, 110)
    accent = "#D34516" if theme == "light" else "#F0652F"
    w = math.ceil(end) + 6
    svg = f"""<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="160" viewBox="0 0 {w} 160" role="img" aria-label="tasksched-rs">
<svg width="160" height="160" viewBox="0 0 256 256">
{icon()}
</svg>
<path fill="{color}" d="{name}"/>
<path fill="{accent}" d="{suffix}"/>
</svg>
"""
    os.makedirs(OUT, exist_ok=True)
    with open(os.path.join(OUT, f"header-{theme}.svg"), "w", newline="\n") as f:
        f.write(svg)
