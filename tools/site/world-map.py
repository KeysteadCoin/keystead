"""Builds site/assets/world.json, the Network page's self-hosted world map.

Input: Natural Earth's 1:110m Admin-0 countries (public domain), as GeoJSON:
  https://raw.githubusercontent.com/nvkelso/natural-earth-vector/master/geojson/ne_110m_admin_0_countries.geojson
Run: python -I tools/site/world-map.py <that file> site/assets/world.json

Output, read by site/assets/live.js:
  { "width", "height", "land": "<SVG path data>",
    "points": { "<ISO 3166-1 alpha-2>": ["<name>", x, y] } }
A flat (equirectangular) map from 84 N to 58 S (Antarctica is left out: no
nodes there worth a dot). Each country's point is Natural Earth's own label
point, so a dot sits inside the country, not at a centroid in the sea. No
third-party tiles or map service: visitors' browsers ask only keysteadcoin.com.
"""

import json
import sys

WIDTH = 1000
NORTH, SOUTH = 84.0, -58.0
SCALE = WIDTH / 360.0
HEIGHT = round((NORTH - SOUTH) * SCALE)


def xy(lon, lat):
    x = (lon + 180.0) * SCALE
    y = (NORTH - max(SOUTH, min(NORTH, lat))) * SCALE
    return round(x, 1), round(y, 1)


def fmt(v):
    s = f"{v:.1f}"
    return s[:-2] if s.endswith(".0") else s


def ring_path(ring):
    out, last = [], None
    for lon, lat in ring:
        p = xy(lon, lat)
        if p == last:
            continue
        out.append(("M" if last is None else "L") + fmt(p[0]) + " " + fmt(p[1]))
        last = p
    return "".join(out) + "Z" if len(out) > 2 else ""


def polygons(geometry):
    if geometry["type"] == "Polygon":
        return [geometry["coordinates"]]
    if geometry["type"] == "MultiPolygon":
        return geometry["coordinates"]
    return []


def main(src, dst):
    with open(src, encoding="utf-8") as f:
        data = json.load(f)
    land, points = [], {}
    for feature in data["features"]:
        props = feature["properties"]
        for polygon in polygons(feature["geometry"]):
            # Antarctica and the southern islands below the map's edge.
            if all(lat < SOUTH for _, lat in polygon[0]):
                continue
            for ring in polygon:
                land.append(ring_path(ring))
        # ISO_A2_EH fills the codes ISO_A2 leaves as -99 (France, Norway).
        code = props.get("ISO_A2_EH") or props.get("ISO_A2")
        if not code or len(code) != 2 or not code.isalpha():
            continue
        lon, lat = props.get("LABEL_X"), props.get("LABEL_Y")
        if lon is None or lat is None or lat < SOUTH:
            continue
        x, y = xy(lon, lat)
        points[code.upper()] = [props.get("NAME_EN") or props["NAME"], x, y]
    out = {
        "source": "Natural Earth 1:110m Admin-0 countries (public domain)",
        "width": WIDTH,
        "height": HEIGHT,
        "land": "".join(p for p in land if p),
        "points": dict(sorted(points.items())),
    }
    with open(dst, "w", encoding="utf-8", newline="\n") as f:
        json.dump(out, f, ensure_ascii=False, separators=(",", ":"))
        f.write("\n")
    print(f"{dst}: {len(out['land'])} bytes of outline, {len(points)} countries")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
