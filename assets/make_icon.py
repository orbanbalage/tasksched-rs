# Generates assets/tasksched.ico (and a 256 px PNG) from scratch with Pillow.
# Original artwork: a calendar page with a Rust-orange "RS" header and a clock.
# Usage: python3 assets/make_icon.py assets/tasksched
# Needs the Inter ExtraBold font; set FONT below if it lives elsewhere.
import sys
from PIL import Image, ImageDraw, ImageFont
FONT="/usr/share/fonts/opentype/inter/Inter-ExtraBold.otf"
ORANGE=(206,66,43,255); ORANGE_D=(150,45,28,255)
INK=(38,42,48,255); PAPER=(255,255,255,255); EDGE=(120,126,134,255); GRID=(200,205,212,255)
def render(size):
    S=1024; k=S
    im=Image.new("RGBA",(S,S),(0,0,0,0)); d=ImageDraw.Draw(im)
    small=size<=24
    sw=max(int(S*(0.05 if small else 0.025)),1)
    L,T,Rr,B=0.03*k,0.12*k,0.80*k,0.90*k; rad=0.09*k; HB=0.40*k
    d.rounded_rectangle([L,T,Rr,B],radius=rad,fill=PAPER)
    # header: rounded top, square bottom
    d.rounded_rectangle([L,T,Rr,HB],radius=rad,fill=ORANGE)
    d.rectangle([L,HB-rad,Rr,HB],fill=ORANGE)
    d.line([L,HB,Rr,HB],fill=ORANGE_D,width=sw)
    # outline over everything
    d.rounded_rectangle([L,T,Rr,B],radius=rad,outline=EDGE,width=sw)
    d.rounded_rectangle([L,T,Rr,HB+sw/2],radius=rad,outline=ORANGE_D,width=sw)
    d.rectangle([L+sw,HB-rad,Rr-sw,HB-sw/2],fill=ORANGE)
    d.rectangle([L,HB-rad,L+sw,HB],fill=ORANGE_D); d.rectangle([Rr-sw,HB-rad,Rr,HB],fill=ORANGE_D)
    for cx in (0.22,0.61):
        d.rounded_rectangle([(cx-0.035)*k,0.03*k,(cx+0.035)*k,0.19*k],radius=0.035*k,fill=INK)
    if size>=32:
        f=ImageFont.truetype(FONT,int(0.22*k))
        d.text(((L+Rr)/2,0.295*k),"RS",font=f,fill=PAPER,anchor="mm")
    if size>=40:
        for y in (0.49,0.61,0.73):
            for x in (0.12,0.25,0.38):
                d.rounded_rectangle([x*k,y*k,(x+0.08)*k,(y+0.07)*k],radius=0.015*k,fill=GRID)
    # clock, with a transparent gap cut around it
    R=(0.31 if small else 0.28)*k; cx=cy=0.97*k-R
    gap=Image.new("L",(S,S),0); ImageDraw.Draw(gap).ellipse([cx-R-sw*1.5,cy-R-sw*1.5,cx+R+sw*1.5,cy+R+sw*1.5],fill=255)
    im.paste((0,0,0,0),mask=gap); d=ImageDraw.Draw(im)
    d.ellipse([cx-R,cy-R,cx+R,cy+R],fill=INK)
    r2=R*(0.80 if not small else 0.72)
    d.ellipse([cx-r2,cy-r2,cx+r2,cy+r2],fill=PAPER)
    if size>=48:
        for dx,dy in ((0,-1),(1,0),(0,1),(-1,0)):
            a=r2*0.78; b=r2*0.95
            d.line([cx+dx*a,cy+dy*a,cx+dx*b,cy+dy*b],fill=INK,width=int(0.025*k))
    hw=int(R*(0.18 if small else 0.11))
    d.line([cx,cy,cx,cy-r2*0.70],fill=INK,width=hw)
    d.line([cx,cy,cx+r2*0.52,cy],fill=ORANGE,width=hw)
    d.ellipse([cx-hw*0.8,cy-hw*0.8,cx+hw*0.8,cy+hw*0.8],fill=INK)
    return im.resize((size,size),Image.LANCZOS)
sizes=[16,20,24,32,40,48,64,256]
imgs=[render(s) for s in sizes]
out=sys.argv[1]
imgs[-1].save(out+".ico",format="ICO",sizes=[(s,s) for s in sizes],append_images=imgs[:-1])
imgs[-1].save(out+"-256.png")
