"""Generate a synthetic multi-sheet ASCII DXF for load/render benchmarks.

The real reference drawings are customer data and never committed, so this
produces a stand-in with the same *shape*: many title-block frames tiled on
model space, each sheet filled with INSERTs of nested blocks, plus the entity
kinds the plot layer cares about (circles, arcs, wide polylines, splines,
hatches, extruded arcs).

Usage:  python scripts/gen_bench_dxf.py OUT.dxf [cols rows inserts_per_sheet]
ASCII only: the output is plain ASCII DXF, like LibreDWG's dwg2dxf.
"""
import math
import random
import sys


def w(out, code, value):
    out.append(f"{code:>3}\n{value}\n")


def line(out, layer, x1, y1, x2, y2):
    w(out, 0, "LINE"); w(out, 8, layer)
    w(out, 10, x1); w(out, 20, y1); w(out, 30, 0)
    w(out, 11, x2); w(out, 21, y2); w(out, 31, 0)


def circle(out, layer, x, y, r):
    w(out, 0, "CIRCLE"); w(out, 8, layer)
    w(out, 10, x); w(out, 20, y); w(out, 30, 0); w(out, 40, r)


def arc(out, layer, x, y, r, a0, a1, extrusion_z=1):
    w(out, 0, "ARC"); w(out, 8, layer)
    w(out, 10, x); w(out, 20, y); w(out, 30, 0); w(out, 40, r)
    w(out, 50, a0); w(out, 51, a1)
    if extrusion_z != 1:
        w(out, 210, 0); w(out, 220, 0); w(out, 230, extrusion_z)


def lwpoly(out, layer, pts, closed=False, width=None):
    w(out, 0, "LWPOLYLINE"); w(out, 8, layer)
    w(out, 90, len(pts)); w(out, 70, 1 if closed else 0)
    if width:
        w(out, 43, width)
    for x, y in pts:
        w(out, 10, x); w(out, 20, y)


def spline(out, layer, ctrl):
    degree = 3
    n = len(ctrl)
    knots = [0.0] * (degree + 1) + [float(i) for i in range(1, n - degree)] + [float(n - degree)] * (degree + 1)
    w(out, 0, "SPLINE"); w(out, 8, layer)
    w(out, 70, 8); w(out, 71, degree); w(out, 72, len(knots)); w(out, 73, n); w(out, 74, 0)
    for k in knots:
        w(out, 40, k)
    for x, y in ctrl:
        w(out, 10, x); w(out, 20, y); w(out, 30, 0)


def hatch(out, layer, x, y, size, solid):
    w(out, 0, "HATCH"); w(out, 8, layer)
    w(out, 10, 0); w(out, 20, 0); w(out, 30, 0)
    w(out, 210, 0); w(out, 220, 0); w(out, 230, 1)
    w(out, 2, "SOLID" if solid else "ANSI31")
    w(out, 70, 1 if solid else 0); w(out, 71, 0)
    w(out, 91, 1)
    w(out, 92, 3); w(out, 72, 0); w(out, 73, 1); w(out, 93, 4)
    for px, py in [(x, y), (x + size, y), (x + size, y + size), (x, y + size)]:
        w(out, 10, px); w(out, 20, py)
    w(out, 97, 0)
    w(out, 75, 0); w(out, 76, 1)
    if not solid:
        w(out, 52, 0); w(out, 41, 1); w(out, 77, 0); w(out, 78, 1)
        w(out, 53, 45); w(out, 43, 0); w(out, 44, 0)
        w(out, 45, -size / 40); w(out, 46, size / 40); w(out, 79, 0)
    w(out, 98, 0)


def insert(out, layer, name, x, y, sx=1.0, rot=0.0):
    w(out, 0, "INSERT"); w(out, 8, layer); w(out, 2, name)
    w(out, 10, x); w(out, 20, y); w(out, 30, 0)
    w(out, 41, sx); w(out, 42, sx); w(out, 43, sx); w(out, 50, rot)


def block(out, name, body):
    w(out, 0, "BLOCK"); w(out, 8, "0"); w(out, 2, name); w(out, 70, 0)
    w(out, 10, 0); w(out, 20, 0); w(out, 30, 0); w(out, 3, name)
    out.append("".join(body))
    w(out, 0, "ENDBLK"); w(out, 8, "0")


def main():
    path = sys.argv[1]
    cols = int(sys.argv[2]) if len(sys.argv) > 2 else 6
    rows = int(sys.argv[3]) if len(sys.argv) > 3 else 4
    per_sheet = int(sys.argv[4]) if len(sys.argv) > 4 else 400
    rnd = random.Random(7)
    sw, sh = 42000.0, 29700.0
    gap = 3000.0

    out = []
    w(out, 0, "SECTION"); w(out, 2, "HEADER")
    w(out, 9, "$ACADVER"); w(out, 1, "AC1027")
    w(out, 9, "$DWGCODEPAGE"); w(out, 3, "ANSI_1252")
    w(out, 9, "$LTSCALE"); w(out, 40, 1.0)
    w(out, 0, "ENDSEC")

    w(out, 0, "SECTION"); w(out, 2, "TABLES")
    w(out, 0, "TABLE"); w(out, 2, "LTYPE"); w(out, 70, 2)
    w(out, 0, "LTYPE"); w(out, 2, "CONTINUOUS"); w(out, 70, 0); w(out, 3, "Solid line"); w(out, 72, 65); w(out, 73, 0); w(out, 40, 0)
    w(out, 0, "LTYPE"); w(out, 2, "DASHED"); w(out, 70, 0); w(out, 3, "Dashed"); w(out, 72, 65); w(out, 73, 2); w(out, 40, 600)
    w(out, 49, 400); w(out, 49, -200)
    w(out, 0, "ENDTAB")
    w(out, 0, "TABLE"); w(out, 2, "LAYER"); w(out, 70, 4)
    for i, (n, c, lw, lt) in enumerate([("0", 7, 25, "CONTINUOUS"), ("WALL", 1, 50, "CONTINUOUS"),
                                       ("EQUIP", 3, 25, "CONTINUOUS"), ("HIDDEN", 5, 18, "DASHED")]):
        w(out, 0, "LAYER"); w(out, 2, n); w(out, 70, 0); w(out, 62, c); w(out, 6, lt); w(out, 370, lw)
    w(out, 0, "ENDTAB")
    w(out, 0, "ENDSEC")

    w(out, 0, "SECTION"); w(out, 2, "BLOCKS")

    # Title block frame: outer rectangle plus an inner border.
    frame = []
    lwpoly(frame, "0", [(0, 0), (sw, 0), (sw, sh), (0, sh)], closed=True)
    lwpoly(frame, "0", [(500, 500), (sw - 500, 500), (sw - 500, sh - 500), (500, sh - 500)], closed=True)
    block(out, "TITLEBLOCK_A3", frame)

    # Leaf part: a busy little symbol (lines, circles, arcs, a wide polyline).
    part = []
    for i in range(60):
        a = rnd.uniform(0, math.tau)
        r = rnd.uniform(40, 400)
        line(part, "EQUIP", 0, 0, r * math.cos(a), r * math.sin(a))
    for i in range(12):
        circle(part, "EQUIP", rnd.uniform(-300, 300), rnd.uniform(-300, 300), rnd.uniform(10, 120))
    for i in range(8):
        arc(part, "WALL", 0, 0, 100 + 40 * i, i * 20, i * 20 + 150)
    lwpoly(part, "WALL", [(-300, -300), (300, -300), (300, 300), (-300, 300)], closed=True, width=12)
    block(out, "PART", part)

    # Mid-level assembly nesting the part, so block expansion is not flat.
    asm = []
    for i in range(6):
        insert(asm, "0", "PART", i * 700.0, 0.0, 0.8, i * 15.0)
    arc(asm, "WALL", 0, 0, 900, 10, 80, extrusion_z=-1)
    block(out, "ASSEMBLY", asm)
    w(out, 0, "ENDSEC")

    w(out, 0, "SECTION"); w(out, 2, "ENTITIES")
    for r in range(rows):
        for c in range(cols):
            ox = c * (sw + gap)
            oy = -r * (sh + gap)
            insert(out, "0", "TITLEBLOCK_A3", ox, oy)
            for i in range(per_sheet):
                x = ox + rnd.uniform(1500, sw - 3500)
                y = oy + rnd.uniform(1500, sh - 3500)
                if i % 4 == 0:
                    insert(out, "0", "ASSEMBLY", x, y, rnd.uniform(0.6, 1.4), rnd.uniform(0, 360))
                else:
                    insert(out, "0", "PART", x, y, rnd.uniform(0.6, 1.4), rnd.uniform(0, 360))
            for i in range(per_sheet // 4):
                x = ox + rnd.uniform(1500, sw - 3500)
                y = oy + rnd.uniform(1500, sh - 3500)
                lwpoly(out, "WALL", [(x, y), (x + 2000, y), (x + 2000, y + 900)], width=40)
                spline(out, "EQUIP", [(x, y), (x + 300, y + 900), (x + 900, y - 600), (x + 1500, y + 300), (x + 1900, y)])
            for i in range(per_sheet // 10):
                x = ox + rnd.uniform(1500, sw - 5000)
                y = oy + rnd.uniform(1500, sh - 5000)
                hatch(out, "EQUIP", x, y, 1500, solid=(i % 2 == 0))
    w(out, 0, "ENDSEC")
    w(out, 0, "EOF")

    with open(path, "w", newline="\n", encoding="ascii") as f:
        f.write("".join(out))


if __name__ == "__main__":
    main()
