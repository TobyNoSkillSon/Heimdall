"""Rasterise provider marks into 16-pt template PNGs (16 px and 32 px, black on transparent), as SOURCES.md describes:
the source vectors unedited, cropped to their bounds, filled by exact supersampled coverage (nonzero), centred."""
import re, sys
import numpy as np
from PIL import Image

def tokens(d):
    for t in re.findall(r"[MmLlHhVvCcSsQqZz]|-?(?:\d+\.\d*|\.\d+|\d+)(?:[eE][-+]?\d+)?", d):
        yield t

def subpaths(d):
    toks = list(tokens(d)); i = 0; cmd = None
    cur = (0.0, 0.0); start = cur; poly = []; out = []; last_ctrl = None
    def num():
        nonlocal i; v = float(toks[i]); i += 1; return v
    def bez(p0, p1, p2, p3, n=48):
        return [((1-t)**3*p0[0]+3*(1-t)**2*t*p1[0]+3*(1-t)*t**2*p2[0]+t**3*p3[0],
                 (1-t)**3*p0[1]+3*(1-t)**2*t*p1[1]+3*(1-t)*t**2*p2[1]+t**3*p3[1]) for t in (k/n for k in range(1, n+1))]
    while i < len(toks):
        if re.match(r"[A-Za-z]", toks[i]): cmd = toks[i]; i += 1
        rel = cmd.islower(); C = cmd.upper()
        ox, oy = cur if rel else (0.0, 0.0)
        if C == 'M':
            if len(poly) > 1: out.append(poly)
            cur = (ox+num(), oy+num()); start = cur; poly = [cur]; cmd = 'l' if rel else 'L'; last_ctrl = None
        elif C == 'L': cur = (ox+num(), oy+num()); poly.append(cur); last_ctrl = None
        elif C == 'H': cur = ((cur[0] if rel else 0)+num(), cur[1]); poly.append(cur); last_ctrl = None
        elif C == 'V': cur = (cur[0], (cur[1] if rel else 0)+num()); poly.append(cur); last_ctrl = None
        elif C == 'C':
            p1 = (ox+num(), oy+num()); p2 = (ox+num(), oy+num()); p3 = (ox+num(), oy+num())
            poly += bez(cur, p1, p2, p3); cur = p3; last_ctrl = p2
        elif C == 'S':
            p1 = (2*cur[0]-last_ctrl[0], 2*cur[1]-last_ctrl[1]) if last_ctrl else cur
            p2 = (ox+num(), oy+num()); p3 = (ox+num(), oy+num())
            poly += bez(cur, p1, p2, p3); cur = p3; last_ctrl = p2
        elif C == 'Z':
            if len(poly) > 1: out.append(poly)
            cur = start; poly = [cur]; last_ctrl = None
        else: raise SystemExit('unsupported command ' + cmd)
    if len(poly) > 1: out.append(poly)
    return out

def coverage(polys, x0, y0, scale, px, ss=24):
    """Nonzero-winding coverage on a px×px canvas; (x0, y0) is the canvas origin in source units, `scale` px per unit."""
    n = px * ss
    ys = (np.arange(n) + 0.5) / ss
    xs = (np.arange(n) + 0.5) / ss
    wind = np.zeros((n, n), dtype=np.int32)
    for poly in polys:
        pts = [((x - x0) * scale, (y - y0) * scale) for x, y in poly]
        if pts[0] != pts[-1]: pts.append(pts[0])
        for (ax, ay), (bx, by) in zip(pts, pts[1:]):
            if ay == by: continue
            d = 1 if by > ay else -1
            lo, hi = min(ay, by), max(ay, by)
            rows = np.nonzero((ys >= lo) & (ys < hi))[0]
            if rows.size == 0: continue
            t = (ys[rows] - ay) / (by - ay)
            cx = ax + t * (bx - ax)
            for r, c in zip(rows, cx):
                wind[r, xs > c] += d   # crossing to the left of the sample: count it
    inside = (wind != 0).astype(np.float64)
    return inside.reshape(px, ss, px, ss).mean(axis=(1, 3))

def vector_mark(paths, size_pt, out, by='height'):
    polys = [p for d in paths for p in subpaths(d)]
    allx = [x for p in polys for x, _ in p]; ally = [y for p in polys for _, y in p]
    bx0, bx1, by0, by1 = min(allx), max(allx), min(ally), max(ally)
    w, h = bx1 - bx0, by1 - by0
    for px, suffix in ((16, ''), (32, '@2x')):
        s = px / 16.0
        extent = size_pt * s
        scale = extent / (h if by == 'height' else w if by == 'width' else max(w, h))
        x0 = bx0 - ((px - w * scale) / 2) / scale
        y0 = by0 - ((px - h * scale) / 2) / scale
        a = coverage(polys, x0, y0, scale, px)
        rgba = np.zeros((px, px, 4), dtype=np.uint8); rgba[..., 3] = np.round(a * 255).astype(np.uint8)
        Image.fromarray(rgba, 'RGBA').save(out + suffix + '.png')

def alpha_mark(src, size_pt, out, by='width'):
    im = Image.open(src).convert('RGBA'); a = im.split()[-1]
    # The colour mark is drawn at ~88-98 % alpha under its gradient; a template is one solid ink: the interior's
    # lowest alpha (220) becomes opaque, the edges keep their coverage in proportion.
    a = a.point(lambda v: min(255, round(v * 255 / 220)))
    a = a.crop(a.getbbox()); w, h = a.size
    for px, suffix in ((16, ''), (32, '@2x')):
        s = px / 16.0; extent = size_pt * s
        k = extent / (w if by == 'width' else h if by == 'height' else max(w, h))
        nw, nh = max(1, round(w * k)), max(1, round(h * k))
        r = a.resize((nw, nh), Image.LANCZOS)
        canvas = Image.new('L', (px, px), 0); canvas.paste(r, ((px - nw) // 2, (px - nh) // 2))
        rgba = Image.new('RGBA', (px, px), (0, 0, 0, 0)); rgba.putalpha(canvas)
        rgba.save(out + suffix + '.png')

if __name__ == '__main__':
    kind, src, size, out = sys.argv[1], sys.argv[2], float(sys.argv[3]), sys.argv[4]
    by = sys.argv[5] if len(sys.argv) > 5 else 'max'
    if kind == 'svg':
        paths = re.findall(r'\sd="([^"]+)"', open(src).read())
        vector_mark(paths, size, out, by)
    else:
        alpha_mark(src, size, out, by)
