#!/usr/bin/env python3
"""Check the demo with the external pylivemaker and Pillow readers."""

import argparse
from io import BytesIO
from pathlib import Path

from PIL import Image
from livemaker.archive import LMArchive
from livemaker.lpb import LMProject
from livemaker.lsb.lmscript import LMScript


def read_dialogue(command):
    lines = [""]
    for glyph in command["Text"].body:
        if hasattr(glyph, "ch"):
            lines[-1] += glyph.ch
        elif hasattr(glyph, "break_type") and glyph.break_type == 0:
            lines.append("")
    return "\n".join(lines)


def verify(path):
    with LMArchive(path) as archive:
        assert archive.version == 102
        assets = {name: archive.read(name, skip_checksum=False) for name in archive.namelist()}

    project = LMProject.from_file(BytesIO(assets["live.lpb"]))
    assert project.project_name == "Tidal Signals"
    assert project.init_lsb in assets
    scripts = {}
    for name, contents in assets.items():
        if name.endswith(".lsb"):
            script = LMScript.from_file(BytesIO(contents), call_name=name)
            assert script.version == 117 and script.to_lsb() == contents, name
            scripts[name] = script

    script = scripts[project.init_lsb]
    image_command = next(cmd for cmd in script.commands if cmd.type.name == "ImgNew")
    image_path = image_command["PR_SOURCE"].entries[0].operands[0].value
    with Image.open(BytesIO(assets[image_path])) as image:
        assert image.format == "PNG" and image.size == (640, 480)
        image.verify()

    opening = next(cmd for cmd in script.commands if cmd.type.name == "TextIns")
    assert read_dialogue(opening) == (
        "Mira: The fog lifted just before the last ferry.\n"
        "The lighthouse blinks twice. Where do we go?"
    )
    (_, menu), = script.get_menus(run_order=False)
    assert [choice.text for choice in menu.choices] == ["Follow the lighthouse", "Wait on the pier"]
    outcomes = []
    for choice in menu.choices:
        target = scripts[choice.target.Page]
        label = next(cmd for cmd in target.commands if cmd.LineNo == choice.target["Label"])
        assert label.type.name == "Label"
        ending = next(cmd for cmd in target.commands if cmd.LineNo > label.LineNo and cmd.type.name == "TextIns")
        assert ending["Text"].body[-1].break_type == 1
        outcomes.append(read_dialogue(ending))
        print(f"{choice.text} -> {choice.target}")
    assert outcomes == [
        "Mira: The keeper left a lantern on the steps.\nTogether we light the way for the last ferry.",
        "Mira: I can hear the ferry through the fog.\nWe wave until someone on deck waves back.",
    ]
    print(f"OK: VF v102, {len(scripts)} LSB v117 scripts, PNG background, and both outcomes")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path, nargs="?", default=Path(__file__).with_name("game.dat"))
    verify(parser.parse_args().archive)
