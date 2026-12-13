#!/usr/bin/env python3
"""Regenerate the vendored Material Symbols subset font.

The upstream `material-symbols` woff2 is a 3.96 MB variable font covering
~6,600 icons on four axes (FILL/GRAD/opsz/wght). The dashboard only ever
renders icons whose names appear as literals in web/src, always at
wght=400 / GRAD=0 / opsz=24 with FILL 0 or 1 (see global.css
.material-symbols-outlined / .fill-1). Shipping the full font made every
page download 3.96 MB before any icon could paint (font-display: block).

This script subsets to the glyphs referenced from web/src (plus the
a-z0-9_ component glyphs ligatures are formed from) and pins the unused
variation axes, keeping FILL. Result: ~47 KB.

Re-run after adding an icon whose name is not already in the subset
(a missing icon renders as its literal ligature text, e.g. "expand_more").
`scripts/check-icon-subset.mjs` (wired into `pnpm build` / `pnpm test`)
fails the build when source references an icon outside the subset, so a
stale subset cannot ship silently:

    pip install fonttools brotli   # brotli for woff2
    python3 web/scripts/subset-material-symbols.py

Requires node_modules/material-symbols (pnpm install) as the source font.
"""
import pathlib
import re
import string
import subprocess
import sys
import tempfile

WEB = pathlib.Path(__file__).resolve().parent.parent
SOURCE = WEB / "node_modules/material-symbols/material-symbols-outlined.woff2"
OUTPUT = WEB / "src/shared/components/styles/material-symbols-outlined.subset.woff2"


def referenced_glyphs() -> list[str]:
    from fontTools.ttLib import TTFont

    font = TTFont(SOURCE)
    glyph_order = set(font.getGlyphOrder())
    tokens: set[str] = set()
    for path in (WEB / "src").rglob("*"):
        if path.suffix in (".tsx", ".ts", ".astro", ".css"):
            tokens.update(re.findall(r"[a-z][a-z0-9_]+", path.read_text(errors="ignore")))
    icons = sorted(glyph_order & tokens)
    cmap = font.getBestCmap()
    components = [
        cmap[ord(c)]
        for c in string.ascii_lowercase + string.digits + "_"
        if ord(c) in cmap
    ]
    glyphs = icons + [f"{i}.fill" for i in icons] + components + ["space", ".notdef"]
    return sorted({g for g in glyphs if g in glyph_order})


def main() -> int:
    if not SOURCE.exists():
        print(f"source font not found: {SOURCE} (run pnpm install first)", file=sys.stderr)
        return 1
    glyphs = referenced_glyphs()
    print(f"keeping {len(glyphs)} glyphs")
    with tempfile.TemporaryDirectory() as tmp:
        glyphs_file = pathlib.Path(tmp) / "glyphs.txt"
        glyphs_file.write_text("\n".join(glyphs))
        subset = pathlib.Path(tmp) / "subset.woff2"
        # --no-layout-closure is essential: keeping a-z for ligature
        # formation would otherwise pull every icon back in through the
        # rlig/rclt ligature closure. Layout rules are pruned to the
        # retained glyphs instead.
        subprocess.run(
            [
                sys.executable, "-m", "fontTools.subset", str(SOURCE),
                f"--output-file={subset}", "--flavor=woff2",
                f"--glyphs-file={glyphs_file}",
                "--layout-features=rclt,rlig", "--no-layout-closure",
                "--name-IDs=*",
            ],
            check=True,
        )
        # Pin axes the CSS never varies; FILL stays variable for .fill-1.
        subprocess.run(
            [
                sys.executable, "-m", "fontTools.varLib.instancer", str(subset),
                "wght=400", "GRAD=0", "opsz=24", "-o", str(OUTPUT),
            ],
            check=True,
        )
    print(f"wrote {OUTPUT} ({OUTPUT.stat().st_size} bytes, source {SOURCE.stat().st_size})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
