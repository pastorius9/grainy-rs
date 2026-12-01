"""Rebuild the two upright UI weights with fontTools 4.67.0, from the repo root.

python tools/subset_ui_fonts.py "C:/Windows/Fonts/NotoSansKR-VF.ttf" "<font directory>/Archivo-VariableFont_wdth,wght.ttf"
"""
import argparse
from pathlib import Path
import unicodedata

from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "crates/grainy-app/assets/fonts"


def build(path, family, chars, weight, style):
    font = TTFont(path, recalcTimestamp=False)
    names = font["name"]
    assert "SIL Open Font License, Version 1.1" in names.getDebugName(13)
    assert font["OS/2"].fsType == 0
    options = subset.Options()
    options.hinting = False
    options.name_IDs = ["*"]
    options.layout_features = ["*"]
    sub = subset.Subsetter(options=options)
    sub.populate(unicodes=chars)
    sub.subset(font)
    axes = {axis.axisTag: axis.defaultValue for axis in font["fvar"].axes}
    instantiateVariableFont(font, dict(axes, wght=weight), inplace=True)
    # egui draws default glyphs. Make tabular alternates the default for digits.
    cmap = font.getBestCmap()
    if "GSUB" in font:
        gsub = font["GSUB"].table
        for feature in gsub.FeatureList.FeatureRecord:
            if feature.FeatureTag == "tnum":
                for idx in feature.Feature.LookupListIndex:
                    for table in gsub.LookupList.Lookup[idx].SubTable:
                        for cp in range(48, 58):
                            alt = getattr(table, "mapping", {}).get(cmap.get(cp))
                            if alt:
                                for mapping in font["cmap"].tables:
                                    if mapping.isUnicode() and cp in mapping.cmap:
                                        mapping.cmap[cp] = alt
    cmap = font.getBestCmap()
    if 48 in cmap:
        assert len({font["hmtx"][cmap[d]][0] for d in range(48, 58)}) == 1
    ps = family.replace(" ", "") + "-" + style
    values = {1: family, 2: style, 3: ps, 4: family + " " + style, 6: ps, 16: family, 17: style}
    names.names = [n for n in names.names if n.nameID not in values and n.nameID not in (21, 22, 25)]
    for key, value in values.items():
        names.setName(value, key, 3, 1, 0x409)
    OUT.mkdir(exist_ok=True, parents=True)
    target = OUT / (ps + ".ttf")
    font.save(target)
    print(target.name, target.stat().st_size)


def main():
    args = argparse.ArgumentParser()
    args.add_argument("korean", type=Path)
    args.add_argument("latin", type=Path)
    paths = args.parse_args()
    latin = set(range(0x20, 0x250)) | set(range(0x2000, 0x2070))
    symbols = {ord(c) for path in (ROOT / "crates/grainy-app/src").rglob("*.rs")
               for c in path.read_text(encoding="utf8") if unicodedata.category(c)[0] in "PS"}
    hangul = set()
    for first, last in [(0x1100, 0x11ff), (0x3130, 0x318f), (0xa960, 0xa97f),
                        (0xac00, 0xd7a3), (0xd7b0, 0xd7ff), (0xffa0, 0xffdc)]:
        hangul.update(range(first, last + 1))
    for weight, style in [(400, "Regular"), (600, "SemiBold")]:
        build(paths.latin, "Viewfinder Latin", latin | symbols, weight, style)
        build(paths.korean, "Viewfinder Hangul", hangul | (symbols - latin), weight, style)


if __name__ == "__main__":
    main()
