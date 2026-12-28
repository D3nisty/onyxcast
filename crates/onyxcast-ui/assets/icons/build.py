"""Makes onyxcast-icons.ttf, the icons where Windows' own font is missing.

The UI names icons by the code points of Segoe Fluent Icons, which only
Windows has. This takes the same pictures from Microsoft's Fluent UI System
Icons (MIT, see LICENSE) and gives them those code points.

    uv run --with fonttools build.py <folder with FluentSystemIcons-*.ttf/json>

The folder is `fonts/` of github.com/microsoft/fluentui-system-icons; made
with commit acc9fdaa5aa29883ff9acf9b5c944c18d2eb7331. A code point that is
missing here fails the test `every_icon_is_in_the_font`.
"""

import json
import sys
from pathlib import Path

from fontTools import subset
from fontTools.merge import Merger
from fontTools.ttLib import TTFont
from fontTools.ttLib.scaleUpem import scale_upem

# "*" in front: the filled version.
ICONS = {
    0xE700: "navigation",
    0xE70D: "chevron_down",
    0xE70F: "edit",
    0xE710: "add",
    0xE711: "dismiss",
    0xE712: "more_horizontal",
    0xE713: "settings",
    0xE714: "video",
    0xE716: "people",
    0xE71C: "filter",
    0xE71D: "text_bullet_list_ltr",
    0xE71E: "search",
    0xE71F: "zoom_out",
    0xE720: "mic",
    0xE721: "search",
    0xE722: "camera",
    0xE724: "send",
    0xE72A: "arrow_right",
    0xE72B: "arrow_left",
    0xE72C: "arrow_clockwise",
    0xE72E: "lock_closed",
    0xE734: "star",
    0xE738: "subtract",
    0xE73B: "*stop",
    0xE73E: "checkmark",
    0xE73F: "arrow_minimize",
    0xE740: "arrow_maximize",
    0xE74A: "arrow_up",
    0xE74B: "arrow_down",
    0xE74D: "delete",
    0xE74E: "save",
    0xE74F: "speaker_mute",
    0xE765: "keyboard",
    0xE767: "speaker_2",
    0xE768: "play",
    0xE769: "pause",
    0xE76B: "chevron_left",
    0xE76C: "chevron_right",
    0xE76E: "emoji",
    0xE774: "globe",
    0xE77F: "clipboard_paste",
    0xE785: "lock_open",
    0xE789: "megaphone",
    0xE790: "color",
    0xE799: "slide_size",
    0xE7A6: "arrow_redo",
    0xE7A7: "arrow_undo",
    0xE7A8: "crop",
    0xE7BA: "warning",
    0xE7C1: "flag",
    0xE7C4: "dual_screen",
    0xE7C8: "record",
    0xE7C9: "cursor_click",
    0xE7F0: "closed_caption",
    0xE7F4: "tv",
    0xE7F6: "headphones",
    0xE7FC: "games",
    0xE80A: "grid",
    0xE81C: "history",
    0xE823: "clock",
    0xE838: "folder_open",
    0xE890: "eye",
    0xE892: "previous",
    0xE893: "next",
    0xE896: "arrow_download",
    0xE898: "arrow_upload",
    0xE8A3: "zoom_in",
    0xE8A5: "document",
    0xE8A7: "open",
    0xE8A9: "apps_list",
    0xE8AB: "arrow_swap",
    0xE8AC: "rename",
    0xE8AF: "remote",
    0xE8B2: "movies_and_tv",
    0xE8BD: "chat",
    0xE8C6: "cut",
    0xE8C7: "payment",
    0xE8C8: "copy",
    0xE8CB: "arrow_sort",
    0xE8D6: "music_note_2",
    0xE8DE: "arrow_exit",
    0xE8E1: "thumb_like",
    0xE8EA: "phone",
    0xE8F1: "library",
    0xE916: "timer",
    0xE93E: "live",
    0xE945: "flash",
    0xE946: "info",
    0xE9A6: "full_screen_maximize",
    0xE9CE: "question_circle",
    0xE9D5: "task_list_ltr",
    0xE9D9: "pulse",
    0xE9E9: "options",
    0xEA18: "shield",
    0xEA86: "puzzle_piece",
    0xEB51: "heart",
    0xED1A: "eye_off",
    0xF133: "gift",
    0xF140: "prohibited",
    0xF168: "group",
    0xF781: "mic_off",
}


def part(folder: Path, style: str, icons: dict[int, str], out: Path) -> Path:
    """The icons of one style, under their new code points."""
    codes = json.loads((folder / f"FluentSystemIcons-{style}.json").read_text())
    font = TTFont(folder / f"FluentSystemIcons-{style}.ttf")
    cmap = font.getBestCmap()
    new = {}
    for code, name in icons.items():
        # The one drawn for 20 pixels fits the UI's sizes best.
        for size in (20, 24, 16, 28, 32):
            old = codes.get(f"ic_fluent_{name}_{size}_{style.lower()}")
            if old:
                new[code] = cmap[old]
                break
        else:
            sys.exit(f"no icon {name} ({style})")
    for table in font["cmap"].tables:
        table.cmap = dict(new) if table.isUnicode() else {}
    options = subset.Options(notdef_outline=False, glyph_names=False, layout_features=[])
    options.drop_tables += ["GSUB", "GPOS", "GDEF"]
    subsetter = subset.Subsetter(options)
    subsetter.populate(unicodes=list(new))
    subsetter.subset(font)
    scale_upem(font, 2000)
    path = out.with_suffix(f".{style}.ttf")
    font.save(path)
    return path


def main() -> None:
    folder = Path(sys.argv[1])
    out = Path(__file__).with_name("onyxcast-icons.ttf")
    filled = {c: n[1:] for c, n in ICONS.items() if n.startswith("*")}
    regular = {c: n for c, n in ICONS.items() if not n.startswith("*")}
    parts = [part(folder, "Regular", regular, out), part(folder, "Filled", filled, out)]
    font = Merger().merge([str(p) for p in parts])
    for p in parts:
        p.unlink()
    # A line is as high as an icon, so they stand in the middle of it.
    box = font["glyf"]
    tops = [box[g].yMax for g in font.getGlyphOrder() if box[g].numberOfContours]
    bottoms = [box[g].yMin for g in font.getGlyphOrder() if box[g].numberOfContours]
    middle = (max(tops) + min(bottoms)) // 2
    up, down = 2 * middle, 0
    font["hhea"].ascent, font["hhea"].descent, font["hhea"].lineGap = up, down, 0
    os2 = font["OS/2"]
    os2.sTypoAscender, os2.sTypoDescender, os2.sTypoLineGap = up, down, 0
    os2.usWinAscent, os2.usWinDescent = max(up, 0), max(-down, 0)
    names = font["name"]
    names.names = []
    for id_, text in {
        0: "Copyright (c) 2020 Microsoft Corporation (MIT License)",
        1: "Onyxcast Icons",
        2: "Regular",
        3: "Onyxcast Icons",
        4: "Onyxcast Icons",
        6: "OnyxcastIcons",
    }.items():
        names.setName(text, id_, 3, 1, 0x409)
    font["head"].created = font["head"].modified = 0
    font.recalcTimestamp = False
    font.save(out)
    print(out, out.stat().st_size, "bytes,", len(font.getBestCmap()), "icons,", up, down)


main()
