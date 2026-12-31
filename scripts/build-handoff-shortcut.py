#!/usr/bin/env python3
"""Build the handoff shortcut, which talks to the server in
crates/amuseic-app/src/bridge/ios_handoff.rs. Its menu asks whether to play AMuseic's queue
on the iPhone or to send the iPhone's queue to AMuseic.

Usage:
  scripts/build-handoff-shortcut.py
      Update the template that AMuseic on macOS fills with its own address and signs.
  scripts/build-handoff-shortcut.py OUTPUT.shortcut
      Sign one that asks for the address when added, for Windows and Linux users.
      macOS only.
"""

import plistlib
import itertools
import subprocess
import sys
import tempfile
import uuid
from pathlib import Path

GREATER, LESS, BEGINS_WITH, CONTAINS, HAS_VALUE, NO_VALUE = 2, 0, 8, 99, 100, 101
VALUE = "Dictionary Value"
SLOT = "\ufffc"
TEMPLATE = Path(__file__).resolve().parent.parent / "assets/shortcuts/ios-handoff.plist"
# Shortcuts can't read the queue, so each song costs a skip and a wait.
MAX_SONGS_TO_AMUSEIC = 25
SKIP_SECONDS = 2.0
ADDRESS_PLACEHOLDER = "@@address@@"
SIGN_ATTEMPTS = 3
ids = itertools.count(1)


def new_id():
    """The same on every run, so the template only changes when the shortcut does."""
    return str(uuid.uuid5(uuid.NAMESPACE_URL, f"amuseic-ios-handoff-{next(ids)}")).upper()


def output(action, name):
    return {"Type": "ActionOutput", "OutputUUID": action["WFWorkflowActionParameters"]["UUID"], "OutputName": name}


def variable(name):
    return {"Type": "Variable", "VariableName": name}


def token(value):
    return {"Value": value, "WFSerializationType": "WFTextTokenAttachment"}


def text(template, *values):
    """`template` with each SLOT replaced by the next value."""
    slots = [i for i, char in enumerate(template) if char == SLOT]
    assert len(slots) == len(values)
    attachments = {f"{{{i}, 1}}": value for i, value in zip(slots, values)}
    return {"Value": {"string": template, "attachmentsByRange": attachments}, "WFSerializationType": "WFTextTokenString"}


def action(name, **parameters):
    return {
        "WFWorkflowActionIdentifier": f"is.workflow.actions.{name}",
        "WFWorkflowActionParameters": {"UUID": new_id(), **parameters},
    }


def get(source, key):
    return action("getvalueforkey", WFInput=token(source), WFDictionaryKey=key)


def count(value):
    return action("count", Input=token(value), WFCountType="Items")


def append(name, value):
    return action("appendvariable", WFVariableName=name, WFInput=token(value))


def when(value, condition, number, then, otherwise=()):
    return when_matching(value, condition, {"WFNumberValue": number}, then, otherwise)


def when_matching(value, condition, operand, then, otherwise=()):
    group = new_id()
    start = action(
        "conditional",
        GroupingIdentifier=group,
        WFControlFlowMode=0,
        WFCondition=condition,
        WFInput={"Type": "Variable", "Variable": token(value)},
        **operand,
    )
    middle = [action("conditional", GroupingIdentifier=group, WFControlFlowMode=1), *otherwise] if otherwise else []
    return [start, *then, *middle, action("conditional", GroupingIdentifier=group, WFControlFlowMode=2)]


def repeat(items, body):
    group = new_id()
    return [
        action("repeat.each", GroupingIdentifier=group, WFControlFlowMode=0, WFInput=token(items)),
        *body,
        action("repeat.each", GroupingIdentifier=group, WFControlFlowMode=2),
    ]


def menu(prompt, choices):
    """Ask which of `choices`, a dictionary of titles and their actions, to run."""
    group = new_id()
    start = action(
        "choosefrommenu", GroupingIdentifier=group, WFControlFlowMode=0, WFMenuPrompt=prompt, WFMenuItems=list(choices)
    )
    cases = []
    for title, body in choices.items():
        cases += [action("choosefrommenu", GroupingIdentifier=group, WFControlFlowMode=1, WFMenuItemTitle=title), *body]
    return [start, *cases, action("choosefrommenu", GroupingIdentifier=group, WFControlFlowMode=2)]


def restart_if_first():
    """The saved position belongs to the first song, so a missing one starts the next from 0."""
    zero = action("number", WFNumberActionNumber="0")
    reset = action("setvariable", WFVariableName="Position", WFInput=token(output(zero, "Number")))
    return when(variable("Repeat Index"), LESS, "2", [zero, reset])


def find_in_library(filters, otherwise):
    """Add the first library song matching every (property, value), else run `otherwise`."""
    templates = [
        {"Operator": 4, "Values": {"String": text(SLOT, value)}, "Removable": True, "Property": name}
        for name, value in filters
    ]
    found = action(
        "filter.music",
        WFContentItemLimitEnabled=True,
        WFContentItemLimitNumber=1.0,
        WFContentItemFilter={
            "Value": {
                "WFActionParameterFilterPrefix": 1,
                "WFActionParameterFilterTemplates": templates,
                "WFContentPredicateBoundedDate": False,
            },
            "WFSerializationType": "WFContentPredicateTableTemplate",
        },
    )
    music = output(found, "Music")
    matches = count(music)
    return [found, matches, *when(output(matches, "Count"), GREATER, "0", [append("Songs", music)], otherwise)]


def catalog_songs(queue):
    ids = get(queue, "ids")
    missing = get(queue, "missing")
    found = action(
        "searchitunes",
        WFAttribute="Product ID",
        WFSearchTerm=text(SLOT, variable("Repeat Item")),
        WFItemLimit=100.0,
    )
    products = output(found, "iTunes Products")
    matches = count(products)
    add = when(output(matches, "Count"), GREATER, "0", [append("Songs", products)], restart_if_first())
    lookups = repeat(output(ids, VALUE), [found, matches, *add])
    return [ids, *lookups, missing, append("Missing", output(missing, VALUE))]


def library_songs(queue):
    songs = get(queue, "songs")
    parts = [get(variable("Repeat Item"), key) for key in ("title", "artist", "album")]
    title, artist, album = (output(part, VALUE) for part in parts)
    missing = [append("Missing", title), *restart_if_first()]
    by_artist = find_in_library([("Title", title), ("Artist", artist)], missing)
    by_album = find_in_library([("Title", title), ("Album", album)], by_artist)
    exact = find_in_library([("Title", title), ("Artist", artist), ("Album", album)], by_album)
    return [songs, *repeat(output(songs, VALUE), [*parts, *exact])]


def from_amuseic(address):
    fetch = action("downloadurl", WFURL=text(f"http://{SLOT}", output(address, "Text")), WFHTTPMethod="GET")
    queue = output(fetch, "Contents of URL")
    position = get(queue, "position")
    total = get(queue, "total")
    found = count(variable("Songs"))
    play = [
        action(
            "playmusic",
            WFMediaItems=token(variable("Songs")),
            WFPlayMusicActionShuffle="Off",
            WFPlayMusicActionRepeat="None",
        ),
        action("delay", WFDelayTime=1.0),
        action(
            "seek",
            WFSeekBehavior="To Time",
            WFTimeInterval={
                "Value": {"Unit": "sec", "Magnitude": variable("Position")},
                "WFSerializationType": "WFQuantityFieldValue",
            },
        ),
    ]
    nothing = [action("showresult", Text="AMuseic has no songs that this iPhone can play.")]
    report = action(
        "showresult",
        Text=text(
            f"Playing {SLOT} of {SLOT} songs. Not found:\n{SLOT}",
            output(found, "Count"),
            output(total, VALUE),
            variable("Missing"),
        ),
    )
    return [
        fetch,
        position,
        action("setvariable", WFVariableName="Position", WFInput=token(output(position, VALUE))),
        total,
        *catalog_songs(queue),
        *library_songs(queue),
        found,
        *when(output(found, "Count"), GREATER, "0", play, nothing),
        *when(output(found, "Count"), LESS, token(output(total, VALUE)), [report]),
    ]


def music_detail(song, name, key):
    detail = {"Type": "WFPropertyVariableAggrandizement", "PropertyName": name, "PropertyUserInfo": key}
    return {**output(song, "Current Song"), "Aggrandizements": [detail]}


def dictionary(**values):
    """A dictionary parameter with a text value for each key."""
    items = [{"WFItemType": 0, "WFKey": text(key), "WFValue": text(SLOT, value)} for key, value in values.items()]
    return {"Value": {"WFDictionaryFieldValueItems": items}, "WFSerializationType": "WFDictionaryFieldValue"}


def stop_music(volume):
    return [
        action("pausemusic", WFPlayPauseBehavior="Pause"),
        action("setvolume", WFVolume=token(output(volume, "Device Details"))),
    ]


def finish(volume):
    """Report the result and end the shortcut, because Shortcuts can't leave a loop."""
    missing = count(variable("Missing"))
    moved = f"Moved {SLOT} songs to AMuseic."
    return [
        *stop_music(volume),
        missing,
        *when(
            output(missing, "Count"),
            GREATER,
            "0",
            [action("showresult", Text=text(f"{moved} Not found:\n{SLOT}", variable("Moved"), variable("Missing")))],
            [action("notification", WFNotificationActionBody=text(moved, variable("Moved")))],
        ),
        action("exit"),
    ]


def finish_if_queue_ended(volume):
    """Past the last song, Music pauses at 0:00 on the queue's first one. A song that is still
    loading is at 0:00 too, so look twice."""

    def when_at_start(then):
        time = action("getcurrentsong", Subject="Current Playback Time")
        seconds = action("gettext", WFTextActionText=text(SLOT, output(time, "Current Playback Time")))
        zero = {"WFConditionalActionString": "0"}
        return [time, seconds, *when_matching(output(seconds, "Text"), BEGINS_WITH, zero, then)]

    return when_at_start([action("delay", WFDelayTime=SKIP_SECONDS), *when_at_start(finish(volume))])


def send(address, volume, song, **extra):
    """POST the song. Every good reply has "moved"; anything else ends the shortcut."""
    post = action(
        "downloadurl",
        WFURL=text(f"http://{SLOT}", output(address, "Text")),
        WFHTTPMethod="POST",
        WFHTTPBodyType="JSON",
        WFJSONValues=dictionary(
            title=music_detail(song, "Title", "title"),
            artist=music_detail(song, "Artist", "artist"),
            album=music_detail(song, "Album", "albumTitle"),
            duration=music_detail(song, "Duration", "playbackDuration"),
            **extra,
        ),
    )
    reply = output(post, "Contents of URL")
    moved, missing, error = (get(reply, key) for key in ("moved", "missing", "error"))
    failed = [
        error,
        *stop_music(volume),
        action("showresult", Text=text(f"AMuseic stopped the transfer. {SLOT}", output(error, VALUE))),
        action("exit"),
    ]
    return [
        post,
        moved,
        *when_matching(output(moved, VALUE), NO_VALUE, {}, failed),
        action("setvariable", WFVariableName="Moved", WFInput=token(output(moved, VALUE))),
        missing,
        *when_matching(output(missing, VALUE), HAS_VALUE, {}, [append("Missing", output(missing, VALUE))]),
    ]


def to_amuseic(address):
    volume = action("getdevicedetails", WFDeviceDetail="Current Volume")
    position = action("getcurrentsong", Subject="Current Playback Time")
    first = action("getcurrentsong")
    nothing = [action("showresult", Text="Nothing is playing in Music on this iPhone."), action("exit")]

    def label(song):
        names = (music_detail(song, *detail) for detail in (("Title", "title"), ("Artist", "artist"), ("Album", "albumTitle")))
        return action("gettext", WFTextActionText=text(f"[{SLOT}|{SLOT}|{SLOT}]", *names))

    first_label = label(first)
    song = action("getcurrentsong")
    song_label = label(song)
    group = new_id()
    seen = {"WFConditionalActionString": text(SLOT, output(song_label, "Text"))}
    return [
        volume,
        action("pausemusic", WFPlayPauseBehavior="Pause"),
        position,
        first,
        *when_matching(output(first, "Current Song"), NO_VALUE, {}, nothing),
        *send(address, volume, first, position=output(position, "Current Playback Time")),
        first_label,
        append("Seen", output(first_label, "Text")),
        # The songs have to play, muted, for finish_if_queue_ended to work.
        action("setvolume", WFVolume=0.0),
        action("pausemusic", WFPlayPauseBehavior="Play"),
        action("repeat.count", GroupingIdentifier=group, WFControlFlowMode=0, WFRepeatCount=MAX_SONGS_TO_AMUSEIC - 1.0),
        action("skipforward"),
        action("delay", WFDelayTime=SKIP_SECONDS),
        song,
        *when_matching(output(song, "Current Song"), NO_VALUE, {}, finish(volume)),
        *finish_if_queue_ended(volume),
        song_label,
        # With repeat on, the queue starts over without a pause.
        *when_matching(as_text(variable("Seen")), CONTAINS, seen, finish(volume)),
        append("Seen", output(song_label, "Text")),
        *send(address, volume, song),
        action("repeat.count", GroupingIdentifier=group, WFControlFlowMode=2),
        *finish(volume),
    ]


def as_text(value):
    coercion = {"Type": "WFCoercionVariableAggrandizement", "CoercionItemClass": "WFStringContentItem"}
    return {**value, "Aggrandizements": [coercion]}


def handoff(address_text):
    """The address comes first, because the import question refers to it by index."""
    address = action("gettext", WFTextActionText=address_text)
    choices = {"From AMuseic": from_amuseic(address), "To AMuseic": to_amuseic(address)}
    return [address, *menu("Move music", choices)]


def build(actions, questions):
    return {
        "WFWorkflowMinimumClientVersion": 900,
        "WFWorkflowMinimumClientVersionString": "900",
        "WFWorkflowClientVersion": "2605.0.5",
        "WFWorkflowIcon": {"WFWorkflowIconStartColor": 4282601983, "WFWorkflowIconGlyphNumber": 59511},
        "WFWorkflowTypes": [],
        "WFWorkflowInputContentItemClasses": [],
        "WFWorkflowOutputContentItemClasses": [],
        "WFWorkflowHasOutputFallback": False,
        "WFWorkflowImportQuestions": questions,
        "WFWorkflowActions": actions,
    }


def sign(unsigned, signed):
    """Apple signs online, and `shortcuts` says "The file doesn't exist" when that takes over 10 seconds."""
    command = ["shortcuts", "sign", "-m", "anyone", "-i", str(unsigned), "-o", signed]
    for _ in range(SIGN_ATTEMPTS - 1):
        if subprocess.run(command).returncode == 0:
            return
        print("Signing failed, trying again.", file=sys.stderr)
    subprocess.run(command, check=True)


def main():
    if len(sys.argv) == 1:
        TEMPLATE.write_bytes(plistlib.dumps(build(handoff(ADDRESS_PLACEHOLDER), [])))
        return
    if len(sys.argv) != 2 or sys.argv[1].startswith("-"):
        sys.exit(__doc__)
    question = {
        "ActionIndex": 0,
        "Category": "Parameter",
        "ParameterKey": "WFTextActionText",
        "DefaultValue": "",
        "Text": "Paste the address from AMuseic: Speakers & TVs > Continue on iPhone",
    }
    with tempfile.TemporaryDirectory() as folder:
        unsigned = Path(folder) / "unsigned.shortcut"
        unsigned.write_bytes(plistlib.dumps(build(handoff(""), [question])))
        sign(unsigned, sys.argv[1])


if __name__ == "__main__":
    main()
