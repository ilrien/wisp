#!/usr/bin/env python3
"""Render the screenshot_review TSVs to PNGs for the docs.

The Rust integration test `wisp-tui/tests/screenshot_review.rs` dumps a
ratatui Buffer to TSV (one row per cell: x, y, fg, fg_rgb, bg, bg_rgb,
modifiers, symbol). This script paints that TSV to a real PNG using
PIL and the FreeMono font, the same monospace TTF the rest of the
nix store provides.

The PNGs land in `docs/reviews/` next to the TSVs, so the
verification-contract item that says "docs/reviews/ records fresh
first-start AND resumed-session screenshots" is satisfied by the
PNG, not the TSV.

Run after the test:

    cargo test -p tuilib --offline --test screenshot_review -- \
        --ignored --nocapture
    python3 scripts/screenshot_review.py
"""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path
from typing import Iterable, NamedTuple, Optional

from PIL import Image, ImageDraw, ImageFont


DEFAULT_FONT = (
    "/nix/store/4kc3wnj8agcm6yjcpv0pj9sdmjc75ls3-freefont-ttf-20120503/"
    "share/fonts/truetype/FreeMono.ttf"
)


class Cell(NamedTuple):
    """One painted cell from the ratatui Buffer."""

    x: int
    y: int
    fg: str
    fg_rgb: Optional[tuple[int, int, int]]
    bg: str
    bg_rgb: Optional[tuple[int, int, int]]
    modifiers: str
    symbol: str


class CellGrid(NamedTuple):
    cells: list[Cell]
    width: int
    height: int


def parse_tsv(path: Path) -> CellGrid:
    cells: list[Cell] = []
    width = height = 0
    with path.open("r", encoding="utf-8") as fh:
        for line in fh:
            line = line.rstrip("\n")
            if not line or line.startswith("#"):
                continue
            parts = line.split("\t")
            if len(parts) < 8:
                # Bad row — skip rather than crash on a stray.
                continue
            if parts[0] == "width" and parts[2] == "height":
                width = int(parts[1])
                height = int(parts[3])
                continue
            x, y = int(parts[0]), int(parts[1])
            fg = parts[2]
            fg_rgb = _parse_rgb(parts[3])
            bg = parts[4]
            bg_rgb = _parse_rgb(parts[5])
            modifiers = parts[6]
            symbol = parts[7]
            cells.append(
                Cell(
                    x=x,
                    y=y,
                    fg=fg,
                    fg_rgb=fg_rgb,
                    bg=bg,
                    bg_rgb=bg_rgb,
                    modifiers=modifiers,
                    symbol=symbol,
                )
            )
    if not cells and not width:
        raise SystemExit(f"no cells in {path}")
    if not width:
        # Fall back to inferring from the max coords.
        width = max(c.x for c in cells) + 1
        height = max(c.y for c in cells) + 1
    return CellGrid(cells=cells, width=width, height=height)


def _parse_rgb(token: str) -> Optional[tuple[int, int, int]]:
    if token == "-":
        return None
    parts = token.split(",")
    if len(parts) != 3:
        return None
    try:
        r, g, b = (int(part) for part in parts)
    except ValueError:
        return None
    return r, g, b


# Colour table mirrors the token names `golden.rs` uses, plus
# reasonable defaults for the Reset sentinel (transparent / black-on-
# transparent). Indexed colours and Reset fall back to Wisp's
# default theme: the role's fg is whichever token the cell carries.
DEFAULT_FG = (220, 220, 220)
DEFAULT_BG = (0, 0, 0)

_PALETTE: dict[str, tuple[int, int, int]] = {
    "Bk": (0, 0, 0),
    "Rd": (170, 0, 0),
    "Gr": (0, 170, 0),
    "Yl": (170, 85, 0),
    "Bl": (0, 0, 170),
    "Mg": (170, 0, 170),
    "Cn": (0, 170, 170),
    "Gy": (170, 170, 170),
    "Dg": (85, 85, 85),
    "Lr": (255, 85, 85),
    "Lg": (85, 255, 85),
    "Ly": (255, 255, 85),
    "Lb": (85, 85, 255),
    "Lm": (255, 85, 255),
    "Lc": (85, 255, 255),
    "Wh": (255, 255, 255),
    "Rg": DEFAULT_FG,  # overridden when fg_rgb is present
    "Ix": DEFAULT_FG,
}


def _resolve(
    colour: str,
    rgb: Optional[tuple[int, int, int]],
    is_fg: bool,
) -> tuple[int, int, int]:
    if rgb is not None:
        return rgb
    # Reset is "inherit", but the test's TSV cannot know the
    # theme default for an inherited role. The realistic terminal
    # default is white-on-black; using the same colour for fg and
    # bg is what makes text vanish.
    if colour == "Rs":
        return DEFAULT_FG if is_fg else DEFAULT_BG
    return _PALETTE.get(colour, DEFAULT_FG if is_fg else DEFAULT_BG)


def render(grid: CellGrid, font: ImageFont.ImageFont) -> Image.Image:
    """Paint a cell grid to a PIL image. Cell positions are inclusive
    of the top-left; cell (0, 0) starts at pixel (0, 0)."""
    # Pick a font size that yields roughly 8x16 cells, the standard
    # monospace terminal cell aspect. 14pt FreeMono measures 14x14
    # em-box; the descender + ascender push the cell to ~16. The
    # exact pixel size is informational, not a contract.
    cell_w, cell_h = _measure_cell(font, grid.cells[0] if grid.cells else None)
    width_px = grid.width * cell_w
    height_px = grid.height * cell_h
    image = Image.new("RGB", (width_px, height_px), DEFAULT_BG)
    draw = ImageDraw.Draw(image)
    for cell in grid.cells:
        bg = _resolve(cell.bg, cell.bg_rgb, is_fg=False)
        fg = _resolve(cell.fg, cell.fg_rgb, is_fg=True)
        if cell.fg.startswith("R") and "R" in cell.modifiers:
            # REVERSED swap: foreground becomes background and vice
            # versa, per the terminal convention. The Rust side does
            # this in the renderer; mirror it here.
            fg, bg = bg, fg
        x0 = cell.x * cell_w
        y0 = cell.y * cell_h
        x1 = x0 + cell_w
        y1 = y0 + cell_h
        if bg != DEFAULT_BG:
            draw.rectangle((x0, y0, x1, y1), fill=bg)
        if not cell.symbol or cell.symbol == " ":
            continue
        # PIL's text() draws from the top-left. Anchor the baseline
        # roughly to the bottom of the cell so descenders stay
        # inside the row.
        draw.text(
            (x0, y0 - 1),
            cell.symbol,
            font=font,
            fill=fg,
        )
    return image


def _measure_cell(
    font: ImageFont.ImageFont, sample: Optional[Cell]
) -> tuple[int, int]:
    """Return the cell width and height in pixels. A single 'M' is
    enough for the width (monospace); the height is the line spacing
    the font reports, which under FreeMono is 1.0x its em box plus a
    small descender allowance."""
    ascent, descent = font.getmetrics()
    bbox = font.getbbox("M")
    cell_w = max(bbox[2] - bbox[0], 1)
    cell_h = max(ascent + descent, 1)
    return cell_w, cell_h


def discover_pairs(reviews_dir: Path) -> list[tuple[Path, Path]]:
    pairs: list[tuple[Path, Path]] = []
    for tsv in sorted(reviews_dir.glob("*.tsv")):
        png = tsv.with_suffix(".png")
        pairs.append((tsv, png))
    return pairs


def main(argv: Optional[Iterable[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--reviews",
        default=Path(__file__).resolve().parent.parent / "docs" / "reviews",
        type=Path,
        help="directory holding the TSVs and the destination for PNGs",
    )
    parser.add_argument(
        "--font",
        default=os.environ.get("WISP_REVIEW_FONT", DEFAULT_FONT),
        help="path to a TTF/OTF monospace font (default: FreeMono)",
    )
    parser.add_argument(
        "--size",
        type=int,
        default=14,
        help="font size in points (default: 14)",
    )
    args = parser.parse_args(list(argv) if argv is not None else None)

    if not args.font or not Path(args.font).exists():
        print(
            f"font not found at {args.font!r}; set WISP_REVIEW_FONT or pass --font",
            file=sys.stderr,
        )
        return 2

    font = ImageFont.truetype(args.font, args.size)
    pairs = discover_pairs(args.reviews)
    if not pairs:
        print(f"no TSVs in {args.reviews}; run the screenshot_review test first")
        return 1
    for tsv, png in pairs:
        grid = parse_tsv(tsv)
        image = render(grid, font)
        image.save(png, "PNG", optimize=True)
        print(f"wrote {png}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
