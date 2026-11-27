#!/usr/bin/env python3
"""Generate an original LiveMaker 3 test project as a VF game.dat."""

import argparse
from io import BytesIO
from pathlib import Path
import tempfile
import zlib

from PIL import Image, ImageDraw
from livemaker.archive import LMArchive, LMCompressType
from livemaker.lpb import LMProject
from livemaker.lsb.command import (
    Calc, Call, CommandType, Exit, Flip, ImgNew, Jump, Label, LabelReference,
    Menu, MesNew, Terminate, TextClr, TextIns, VarNew, Wait,
)
from livemaker.lsb.core import (
    LiveParser, LiveParserArray, OpeData, OpeDataType, OpeFuncType, Param,
    ParamType, PropertyType,
)
from livemaker.lsb.lmscript import LMScript
from livemaker.lsb.novel import BreakType, TDecorate, TWdChar, TWdCondition, TWdLink, TWdOpeReturn, TpWord


TITLE = "Tidal Signals"
ENTRY = "gamemain.lsb"
SELECTOR = r"ノベルシステム\選択メニュー\■選択実行.lsb"
SELECT_CALLBACK = "select.lsb"
BACKGROUND = r"graphics\harbor.png"
MESSAGE_BOX = "dialogue"
MENU = "routes"
SELECTION_ACTIVE = "選択実行中"
SELECTION_VALUE = "選択値"
WIDTH, HEIGHT = 640, 480

INTRO = (
    "Mira: The fog lifted just before the last ferry.",
    "The lighthouse blinks twice. Where do we go?",
)
ROUTES = {
    "Follow the lighthouse": (
        "Mira: The keeper left a lantern on the steps.",
        "Together we light the way for the last ferry.",
    ),
    "Wait on the pier": (
        "Mira: I can hear the ferry through the fog.",
        "We wave until someone on deck waves back.",
    ),
}


def arg(value, *, result="____arg"):
    operand = value if isinstance(value, Param) else Param(value)
    return LiveParser([OpeData(OpeDataType.To, name=result, operands=[operand])])


def var(name):
    return Param(name, type=ParamType.Var)


def flag(value):
    return Param(int(value), type=ParamType.Flag)


def function(kind, *operands, result="____arg"):
    return LiveParser([
        OpeData(OpeDataType.Func, name="____tmp0", func=kind, operands=list(operands)),
        *arg(var("____tmp0"), result=result).entries,
    ])


def selected(choice):
    return LiveParser([
        OpeData(OpeDataType.Equal, name="____tmp0", operands=[var(SELECTION_VALUE), Param(choice)]),
        *arg(var("____tmp0")).entries,
    ])


def trim_choices():
    return LiveParser([
        OpeData(OpeDataType.Func, name="____tmp0", func=OpeFuncType.ArrayToString,
                operands=[var("_tmp")]),
        OpeData(OpeDataType.Func, name="____tmp1", func=OpeFuncType.Trim,
                operands=[var("____tmp0")]),
        *arg(var("____tmp1"), result="_tmp").entries,
    ])


def component(command, matrix, **properties):
    fields = sorted((PropertyType[f"PR_{name}"], value) for name, value in properties.items())
    for index, _ in fields:
        matrix[command.type][index - 1] = True
    return command(
        components=[arg(value) for _, value in fields],
        command_params=matrix[command.type],
    )


def property_matrix():
    # LiveMaker 3.17 uses 64 command rows with 22 bytes of property flags per row.
    return [[False] * (22 * 8) for _ in range(max(CommandType) + 1)]


def script(name, commands, matrix=None):
    for line_number, command in enumerate(commands):
        command.LineNo = line_number
    return LMScript(
        version=117, flags=1, call_name=name,
        command_params=matrix if matrix is not None else property_matrix(),
        commands=commands,
    ).to_lsb()


def dialogue(lines):
    body = []
    glyph_count = sum(map(len, lines))
    for line in lines:
        body.extend(TWdChar(ch=ch, condition=0, link=0, text_speed=0) for ch in line)
        body.append(TWdOpeReturn(condition=0, break_type=BreakType.LINE))
    body[-1] = TWdOpeReturn(condition=0, break_type=BreakType.PAGE)
    default_style = 0xFFFF_FFFF
    word = TpWord(
        version=105,
        decorators=[TDecorate(count=glyph_count, unk2=default_style, unk3=default_style,
                             unk7=default_style, unk10=default_style, unk11=default_style)],
        conditions=[TWdCondition(count=len(body))],
        links=[TWdLink(count=glyph_count)],
        body=body,
    )
    return TextIns(Text=word, Target=arg(MESSAGE_BOX), Hist=arg(flag(True)),
                   Wait=arg(flag(True)), StopEvent=arg(flag(True)))


def main_script():
    matrix = property_matrix()
    commands = [
        component(ImgNew, matrix, NAME="harbor", PARENT="", SOURCE=BACKGROUND, LEFT=0, TOP=0,
                  ZOOMX=256, ZOOMY=256, ALPHA=255, PRIORITY=0, VISIBLE=flag(True)),
        component(MesNew, matrix, NAME=MESSAGE_BOX, LEFT=30, TOP=345, WIDTH=580,
                  HEIGHT=105, PRIORITY=10, VISIBLE=flag(True), COLOR=0x2A2019,
                  ALPHA=235, FONTNAME="Arial", FONTHEIGHT=20, FONTCOLOR=0xFFF5EA,
                  MARGINX=14, MARGINY=14, LINESPACE=6, HANDLEKEY=flag(True)),
        Flip(Wipe=arg(0), Time=arg(0), Reverse=arg(flag(False)), Act=arg(0),
             Delete=arg(flag(False)), Source=arg(""), StopEvent=arg(flag(False)),
             DifferenceOnly=arg(flag(False)), Param=LiveParserArray([arg(0), arg(0)], prefixed=False)),
        VarNew(Name=SELECTION_ACTIVE, Type=ParamType.Flag, InitVal=arg(flag(False))),
        VarNew(Name=SELECTION_VALUE, Type=ParamType.Str, InitVal=arg("")),
        VarNew(Name="_tmp", Type=ParamType.Str, InitVal=arg("")),
        dialogue(INTRO),
        Label(Name="Crossroads"),
        Calc(Calc=arg("", result="_tmp")),
        Calc(Calc=arg(flag(True), result=SELECTION_ACTIVE)),
    ]
    commands.extend(Calc(Calc=function(OpeFuncType.AddArray, var("_tmp"), Param(choice))) for choice in ROUTES)
    commands.extend([
        Calc(Calc=trim_choices()),
        Call(Page=LabelReference(SELECTOR), Calc=arg(flag(True)),
             Params=LiveParserArray([arg(var("_tmp"))])),
        Calc(Calc=arg(flag(False), result=SELECTION_ACTIVE)),
    ])
    jump_index = len(commands)
    commands.extend([None] * len(ROUTES))
    commands.append(Wait(Calc=arg(flag(False)), Time=arg(0), StopEvent=arg(flag(False))))
    commands.append(Terminate())
    for index, (choice, lines) in enumerate(ROUTES.items()):
        commands[jump_index + index] = Jump(Page=LabelReference(ENTRY, len(commands)), Calc=selected(choice))
        commands.extend([
            Label(Name=f"Ending{index + 1}"),
            TextClr(Target=arg(MESSAGE_BOX)),
            dialogue(lines),
            Terminate(),
        ])
    return script(ENTRY, commands, matrix)


def selector_script():
    matrix = property_matrix()
    return script(SELECTOR, [
        component(Menu, matrix, NAME=MENU, LEFT=38, TOP=218, COLOR=0x2A2019,
                  ALPHA=245, PRIORITY=20, FONTNAME="Arial", FONTHEIGHT=20,
                  LINESPACE=9, FONTCOLOR=0xFFF5EA, FONTHOVERCOLOR=0xFFFFFF,
                  HOVERCOLOR=0x746048, ROWCOUNT=2, TEXT=var("_tmp"),
                  MARGINX=18, MARGINY=12, VISIBLE=flag(True), AUTOSCRAP=flag(True),
                  ONSELECT=SELECT_CALLBACK, HANDLEKEY=flag(True)),
        Wait(Calc=function(OpeFuncType.Exists, Param(MENU)), Time=arg(0), StopEvent=arg(flag(False))),
        Exit(Calc=arg(flag(True))),
    ], matrix)


def background_png():
    image = Image.new("RGB", (WIDTH, HEIGHT))
    draw = ImageDraw.Draw(image)
    for y in range(HEIGHT):
        if y < 300:
            color = (20 + y * 104 // 300, 31 + y * 85 // 300, 49 + y * 72 // 300)
        else:
            depth = y - 300
            color = (51 - depth * 27 // 180, 68 - depth * 29 // 180, 85 - depth * 32 // 180)
        draw.line(((0, y), (WIDTH, y)), fill=color)
    draw.ellipse((111, 91, 187, 167), fill="#ebbe8e")
    draw.polygon(((0, 288), (66, 268), (113, 270), (158, 253), (214, 275), (285, 282),
                  (355, 300), (0, 300)), fill="#435168")
    draw.polygon(((360, 299), (403, 275), (448, 271), (489, 250), (536, 242), (582, 257),
                  (640, 266), (640, 312)), fill="#303a50")
    draw.polygon(((0, 307), (74, 293), (179, 300), (254, 325), (0, 352)), fill="#283345")
    for i in range(31):
        x, y = (i * 79 + 33) % 623, 304 + (i * 29) % 152
        draw.line(((x, y), (min(WIDTH - 1, x + 15 + (i % 5) * 8), y)), fill="#596c7b")
    draw.polygon(((458, 348), (555, 327), (640, 404), (640, 480), (603, 480)), fill="#222a38")
    for y in range(359, 449, 14):
        draw.line(((479 + (y - 359) * 9 // 8, y), (607, y - 17)), fill="#46515a", width=2)
    draw.polygon(((523, 253), (529, 163), (551, 163), (557, 252)), fill="#d2bbad")
    draw.polygon(((526, 200), (528, 178), (553, 178), (554, 200)), fill="#965b61")
    draw.rectangle((527, 149, 553, 166), fill="#edbf78", outline="#424456", width=3)
    draw.polygon(((523, 149), (541, 134), (558, 149)), fill="#3c4054")
    draw.line(((540, 150), (540, 163)), fill="#4b4a53", width=2)
    draw.line(((541, 134), (541, 128)), fill="#525467", width=2)
    stream = BytesIO()
    image.save(stream, format="PNG")
    return stream.getvalue()


def build(output):
    packed_size = int.from_bytes(WIDTH.to_bytes(4, "little") + HEIGHT.to_bytes(4, "little"), "little")
    project = LMProject(
        version=117, project_name=TITLE, init_lsb=ENTRY, unk1=packed_size, unk2=packed_size,
        unk3=int.from_bytes(b"PMET", "little"), bool1=1, bool2=1,
        system_settings=[
            {"name": "StatusSoundON", "type": "Flag", "value": 0},
            {"name": "StatusBGMVolume", "type": "Int", "value": 1000},
            {"name": "StatusVoiceVolume", "type": "Int", "value": 1000},
            {"name": "StatusSEVolume", "type": "Int", "value": 1000},
            {"name": "StatusTextSpeed", "type": "Int", "value": 255},
            {"name": "StatusFontName", "type": "Str", "value": "Arial"},
            {"name": "StatusSkipRead", "type": "Flag", "value": 0},
            {"name": "StatusAutoTextWait", "type": "Int", "value": 0},
            # Preserve the built-in LiveNovel status table at player startup.
            {"name": "ステータス隠し選択肢", "type": "Flag", "value": 0},
            {"name": "ステータスCGモードクリア", "type": "Str", "value": ""},
            {"name": "ステータスシーン回想クリア", "type": "Int", "value": -1},
            {"name": "ステータス最終セーブ番号", "type": "Int", "value": -1},
            {"name": "ステータスディスプレイモード", "type": "Int", "value": -1},
            {"name": "ステータスフルスクリーン", "type": "Flag", "value": 0},
            {"name": "ステータスMIDIポート", "type": "Str", "value": ""},
        ],
    ).to_lpb()
    callback = script(SELECT_CALLBACK, [
        Calc(Calc=arg(var("@SelStr"), result=SELECTION_VALUE)),
        Exit(Calc=arg(flag(True))),
    ])
    entries = {
        "live.lpb": project,
        ENTRY: main_script(),
        SELECTOR: selector_script(),
        SELECT_CALLBACK: callback,
        BACKGROUND: background_png(),
    }
    output.mkdir(parents=True, exist_ok=True)
    tempfile.tempdir = str(output.resolve())
    with LMArchive(output / "game.dat", mode="w", version=102) as archive:
        for name, contents in entries.items():
            if name.endswith(".png"):
                archive.writebytes(name, contents, LMCompressType.NONE)
            else:
                archive.writebytes(name, zlib.compress(contents), LMCompressType.ZLIB)
    (output / "livemaker.runtime").write_text("livemaker\n", encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=Path(__file__).resolve().parent)
    build(parser.parse_args().output)
