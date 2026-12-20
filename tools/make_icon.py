"""Generate rec.ico: camera lens + record bar on navy tile."""
import struct, os
SIZES = [16, 24, 32, 48, 64, 128, 256]

def draw(size, tile, ring, dot, bar):
    s = size; px = [[(0,0,0,0)]*s for _ in range(s)]
    r = s*0.18; pad = max(1.0, s*0.06)
    x0,y0,x1,y1 = pad,pad,s-pad-1,s-pad-1
    def in_tile(x,y):
        if x<x0 or x>x1 or y<y0 or y>y1: return False
        cx = min(max(x,x0+r),x1-r); cy = min(max(y,y0+r),y1-r)
        return (x-cx)**2+(y-cy)**2<=r*r or (x0+r<=x<=x1-r) or (y0+r<=y<=y1-r)
    lcx,lcy,lr = s*0.5, s*0.44, s*0.26
    rw = max(1.0, s*0.055)
    by0, by1 = s*0.74, s*0.86
    bx0, bx1 = s*0.30, s*0.70
    br = (by1-by0)*0.5
    for y in range(s):
        for x in range(s):
            if not in_tile(x,y): continue
            col = tile
            d = ((x+0.5-lcx)**2+(y+0.5-lcy)**2)**0.5
            if abs(d-lr)<=rw/2: col = ring
            elif d<lr-rw/2:
                col = (max(0,tile[0]-26),max(0,tile[1]-34),max(0,tile[2]-40),255)
                fd = ((x+0.5-(lcx-lr*0.32))**2+(y+0.5-(lcy+lr*0.30))**2)**0.5
                if fd<=lr*0.22: col = dot
            if bx0<=x<=bx1 and by0<=y<=by1:
                ex = min(x-bx0,bx1-x)
                if ex>=br or (by0+br<=y<=by1-br): col = bar
            px[y][x] = (col[0],col[1],col[2],255)
    return px

def bgra(rows):
    out = bytearray()
    for row in rows:
        for (r_,g_,b_,a_) in row:
            out += bytes([b_,g_,r_,a_])
    return bytes(out)

def write_ico(path, variants):
    payload = bytearray(); entries = b""; cur = 6+16*len(variants)
    for size, rows in variants:
        data = bgra(rows)
        rb = (size+31)//32*4
        mask = b"\x00"*(rb*size)
        payload += data+mask
        w = size if size<256 else 0
        entries += struct.pack("<BBBBHHII", w,w,0,0,1,32,cur,len(data)+len(mask))
        cur += len(data)+len(mask)
    with open(path,"wb") as f:
        f.write(struct.pack("<HHH",0,1,len(variants))+entries+bytes(payload))

NAVY=(0x14,0x1B,0x2E); BLUE=(0x4C,0x8D,0xFF); AMBER=(0xE8,0xA3,0x3D); RED=(0xE5,0x48,0x4D)
variants = [(s, draw(s,NAVY,BLUE,AMBER,BLUE)) for s in SIZES]
_here = os.path.dirname(os.path.abspath(__file__))
write_ico(os.path.join(os.path.dirname(_here), "assets", "rec.ico"), variants)
print("icon written:", SIZES)
