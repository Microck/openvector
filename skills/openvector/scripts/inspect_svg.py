#!/usr/bin/env python3
"""Report SVG structure and physical/CSS size without claiming visual fidelity."""
import argparse
import json
import re
import sys
from collections import Counter
from pathlib import Path
from xml.etree import ElementTree as ET
from xml.parsers import expat


def css_pixels(value):
    if value is None:
        return None
    match = re.fullmatch(r"\s*([+]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?)\s*(px|pt|in|cm|mm|pc)?\s*", value)
    if not match:
        return None
    factors = {None: 1, "px": 1, "pt": 96 / 72, "in": 96, "cm": 96 / 2.54, "mm": 96 / 25.4, "pc": 16}
    return float(match[1]) * factors[match[2]]


def reject_entity(*_):
    raise ValueError("Custom XML entities are not supported.")


def inspect(path):
    raw = path.read_bytes()
    # Keep standard SVG doctypes, but reject entities before expansion in any encoding.
    parser = expat.ParserCreate()
    parser.EntityDeclHandler = reject_entity
    parser.ExternalEntityRefHandler = reject_entity
    parser.SetParamEntityParsing(expat.XML_PARAM_ENTITY_PARSING_NEVER)
    try:
        parser.Parse(raw, True)
    except (expat.ExpatError, LookupError) as error:
        raise ValueError(f"Invalid XML: {error}") from error
    root = ET.fromstring(raw)
    tag = lambda element: element.tag.rsplit("}", 1)[-1]
    if tag(root) != "svg":
        raise ValueError("Root element is not SVG.")
    counts = Counter(tag(element) for element in root.iter())
    paths = [element for element in root.iter() if tag(element) == "path"]
    refs = []
    for element in root.iter():
        for key, value in element.attrib.items():
            if key.rsplit("}", 1)[-1] == "href" and not value.startswith("#"):
                refs.append({"element": tag(element), "kind": "data" if value.startswith("data:") else "external"})
    return {
        "file": str(path),
        "bytes": len(raw),
        "width": root.get("width"),
        "height": root.get("height"),
        "viewBox": root.get("viewBox"),
        "intrinsicCssPixelsAt96Dpi": {"width": css_pixels(root.get("width")), "height": css_pixels(root.get("height"))},
        "elements": dict(sorted(counts.items())),
        "nonemptyPaths": sum(bool(element.get("d", "").strip()) for element in paths),
        "pathDataCharacters": sum(len(element.get("d", "")) for element in paths),
        "imageElements": counts["image"],
        "nonFragmentHrefReferences": refs,
        "validation": "XML structure only; render and compare for appearance, topology, or color fidelity.",
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("files", nargs="+", type=Path)
    args = parser.parse_args()
    results = []
    failed = False
    for path in args.files:
        try:
            results.append(inspect(path))
        except (OSError, ValueError, ET.ParseError) as error:
            results.append({"file": str(path), "error": str(error)})
            failed = True
    print(json.dumps(results, indent=2))
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
