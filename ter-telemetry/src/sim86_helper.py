#!/usr/bin/env python3
"""ter's helper for the sim86 simulator.

    ter_sim86.py run <request.json>    run a program and print the recording
    ter_sim86.py live <request.json>   run a program until told to stop,
                                       printing what it does as it runs
    ter_sim86.py balance               the account's plan and credits
    ter_sim86.py view <run>            the address of sim86's own page
                                       for a run, signed in, no network
    ter_sim86.py version               the sim86 package found and whether
                                       it has a key, no network

Prints exactly one JSON object on standard output, {"ok": true, ...} or
{"ok": false, "error": {"kind": ..., "message": ...}}, and exits 0 either
way: ter reads the object, never the exit code or any text.

`live` prints one JSON object a line before that one, each with an "ev":
"started" (the run exists, paused at 0, and now runs; with the programmed
part's chip signal names when sim86's catalog gives them, and the
"controls" of every part with inputs or events; its "onboard" LEDs and
buttons, from the catalog's description of the programmed part, and the
"analog" nets), "pin" and
"serial" as they happen (pins of the request's "watch" and "show" nets;
on an analog net each "pin" also carries its "volts", said when they
change and at most once per 50 ms of simulated time),
"time" with the board's simulated time ("t_ns") after each look at
the board that finds it further on (ten times a second or so), and in
"behind" each shown net still being read on in slices with how far it
is said, "data"
with what a part of the request's "data_parts" shows ("part", "t_ms",
"state", the whole of it) each time sim86 says it changed,
"lane" (the shown and watched nets measured in buckets, said once sim86 measures
them, before any of their pins and again after a reset), "bucket" (one
lane net's 100 ms of simulated time, said in order once the board is
past it: "from_ns", "to_ns", "edges", "rises", "duty", the "start" and
end "level", its "hz" from its periods when sim86 measured one, and its
"changes" [t_ns, level], every one, while sim86 lists them all (up to
10,000): ter shows the net and keeps its record from its buckets alone,
and a lane net's pins are not said), "gap" (a shown net's stretch, "from_ns" to "to_ns",
not read and never said: too far behind, too busy to say edge by edge,
or a read that failed),
"recording" once the check's time is up (its window in full, in the shape
`run` answers with; a run that ends sooner has none) and "ended". It runs with no simulated-time limit and stops the run when it
reads the line `stop` on standard input, or when standard input closes, so
a ter that dies never leaves a run going.

While a live run goes on, ter may also write a JSON object a line, each
with an "id" and what to "do": "pause" or "resume". The helper does it to
the run and answers with a line holding the same "id": "paused" or
"resumed" with the board's simulated time ("t_ns"), or "refused" with
sim86's "message". "input" sets a part's input ("part", "name", "value")
and "action" sends a part an event ("part", "action"); each answers
with its own name and the board time it takes hold at. A board that runs
runs on: each is a plan of sim86's for a board time a little past the
time last seen (a press soon after another as much later as it was asked
for), answered once sim86 says it did it, with that time. A board ter
paused stays paused, and takes it at the time it holds. "reset" stops
the run and starts a new one from the
same request, paused at 0 and then running, as at the start: the answer
is "reset" with the new run's id ("run"), and every line after it is the
new run's. A reset that cannot start the new run answers "refused" and
ends as any failed start does.

A part's "config" in the board file may carry "inputs", {name: value}:
what the part senses from time 0, set while the board is paused there.
It is ter's, checked against sim86's catalog and not sent to sim86.

The request's "set" lists the inputs check.yaml sets ("pin", "part",
"input", "value", "at_ms"), each checked against the catalog the same way
(a problem is the error "setup", naming the pin); those at 0 ms are start
inputs, set after the board file's own. The later ones are in the
request's scenario.

The request's "type" lists the text check.yaml types into a serial input
("pin", "net", "at_ms", "steps"): each is a drive of the net from at_ms
on, its "steps" [ns after at_ms, "high" | "low" | "release"] as ter
worked them out, planned while the board is paused at 0. In a live run,
"type" ("net", "steps") is planned the same way a little past the time
last seen, and answered "type" with the board time it starts at.

A part whose catalog says its event is a JSON object of one number in a
range ('Event: {"speed_rpm": 0..5000} ...') takes that number as an
input of the same name, set by sending the part that object; null is
allowed when the catalog says {"speed_rpm": null} does something. An
input the catalog lists may be set to null the same way when its
description names such an event for it ('{"distance_cm": null} removes
it'): null is then sent as that event.

An input sim86 has renamed (RENAMED) is set by its old name too, in the
board file, in check.yaml's sets and from the page: it is the new one.
Its control lists the old name in "was".

Written by `ter install sim86` next to the Python environment that holds
the sim86 package, and rewritten by ter when it changes. Do not edit it.
"""
import json
import os
import re
import sys
import threading
import time
import warnings

HELPER = 29

# A trace comes back exact, every edge with its time, only while it has
# few enough edges; past that it is a summary. A slice is cut to hold
# about this many, well under the limit seen (about 1000).
EDGES_PER_SLICE = 600
# No slice is cut finer than this; a net busier than that is kept as lost.
MIN_SLICE_NS = 1_000
# How many reads one net may take; what is left past them is lost.
MAX_READS = 4_000
# A bucket of a summary with at least this many changes, more than this
# many a ms, is a stretch too busy to read edge by edge (a pin toggled in
# a loop with no delay): it is kept as lost, with sim86's count of its
# changes. Its first and last bucket, when wider than EDGE_NS, are read
# finer, so the stretch starts and ends where the net does.
DENSE_MIN = 100
DENSE_PER_MS = 100
EDGE_NS = 100_000
# Lost pieces next to each other are joined up to this long, so a check's
# window still holds whole pieces and a count of the changes in it.
LOST_JOIN_NS = 20_000_000

# sim86 answers for at most this long a window at once, and holds a net's
# recording for the last this long only.
MAX_WINDOW_NS = 10_000_000_000
# So a recording is read a piece of this long at a time, each piece while
# sim86 still holds all of it.
CHUNK_NS = 5_000_000_000
# A run reads its recording as it goes, once this much more is there, or
# once this long has gone by on the wall clock (a slow board), and says
# what it read so far, so ter can end the run once its checks are decided.
READ_AHEAD_NS = 2_000_000_000
PART_EVERY_S = 2.0
# A live run that is checked holds its board while the recording's reads
# are this far behind it (a slow link reads a busy net slower than the
# board makes it), so sim86 still holds what they have to read, and lets
# it run on once they are back within HOLD_UNTIL_NS.
HOLD_NS = 6_000_000_000
HOLD_UNTIL_NS = 4_000_000_000
# A live run: how long to wait between two looks at the nets, how far each
# look reaches back over the one before, and how long past the check's end
# the board runs before its window is read (as `run` does).
POLL_S = 0.1
OVERLAP_NS = 300_000_000
# A look takes longer than POLL_S to come back (about 0.15 s on sim86
# 0.2): this many are out at once, so one still leaves every POLL_S.
LOOKS = 2
TAIL_NS = 300_000_000
# A shown net measured a bucket at a time (Lane): this long a bucket, as
# ter sums a fast line up (model.rs BUCKET_MS), at most this many asked for
# a net in one look, each listing its changes up to this many: every
# change of a net up to 100 kHz, so a bucket alone is the net's record.
BUCKET_NS = 100_000_000
BUCKETS_A_LOOK = 15
BUCKET_LIST = 10_000
# sim86 measures at most this many buckets in one look, whatever the nets.
MEASURES_A_LOOK = 64
# A look at lane nets only asks for this few pixels a trace: their buckets
# carry them, and a trace of 1024 is some 350 kB a look at 1 kHz.
LANE_PIXELS = 16
# sim86 takes at most 10 observations a second from a run (or what its
# package says it takes), and refuses more: the looks and the reads beside
# them leave one fewer in any OBSERVE_S. While a read waits, the looks
# keep LOOKS_SHARE of those and the reads have the rest.
OBSERVES_PER_S = 10
OBSERVE_S = 1.0
LOOKS_SHARE = 0.5
# A look at a busy net comes back as a summary once its window holds more
# than sim86 gives edge by edge (a pin toggled at 1 kHz does within half a
# second): the net is then read on in slices of its own, each cut to hold
# about EDGES_PER_SLICE edges and at most CATCH_UP_NS long, CATCH_UP_READS
# reads a slice, beside the looks (Catcher). A net more than BEHIND_NS
# behind the looks skips on to there.
CATCH_UP_NS = 1_000_000_000
CATCH_UP_READS = 16
# A net whose rate is not known yet is read on a short slice first, so its
# first edges reach the page within a read or two instead of after a whole
# CATCH_UP_NS slice (sixteen reads, seconds on a busy bus); the slice grows
# FIRST_SLICE_GROWS times over each time it comes back quiet.
FIRST_SLICE_NS = 5_000_000
FIRST_SLICE_GROWS = 4
# A run over on its own waits this long at most for those nets.
DRAIN_S = 5.0
BEHIND_NS = 3_000_000_000

# How long what sim86's catalog says of a part is kept beside the helper.
CATALOG_S = 24 * 3600

# What a part senses before it is sent the event that sets an input, where
# the catalog does not say: measured on sim86 0.2 (an HC-SR04 with no
# event sees a target at 100 cm). An input set by an event whose start is
# known neither here nor from the board file is not offered to the page.
EVENT_DEFAULTS = {"HCSR04": {"distance_cm": 100}}

# Inputs sim86 has renamed, by part type, {old: new}: an HC-SR04's
# target was the event input "distance_cm" and is the catalog's input
# "distance", in cm (sim86's catalog, 2026-11-30). The old name still
# sets the new one wherever ter is given an input's name.
RENAMED = {"HCSR04": {"distance_cm": "distance"}}

# The ends of an event input's name that are its unit ("speed_rpm").
UNITS = {"cm", "mm", "m", "in", "us", "ms", "s", "hz", "khz", "mv", "v", "ma", "lux", "deg", "pct", "rpm"}

LOW, HIGH = 1, 2

# An analog net's volts: said at most once per this much simulated time,
# to this many decimals.
VOLTS_EVERY_NS = 50_000_000
VOLTS_DECIMALS = 3

# Pin names that are a supply or a ground, as ter's own list is.
POWER = {"3V3", "3.3V", "5V", "U5V", "E5V", "VIN", "VCC", "VDD", "VDDA", "VBAT", "VBUS", "AVDD", "IOREF", "AREF", "VREF"}


def is_power(pin):
    pin = str(pin).upper()
    return pin.startswith("GND") or pin.endswith("GND") or pin in POWER


class Failed(Exception):
    def __init__(self, kind, message):
        super().__init__(message)
        self.kind, self.message = kind, message


def classify(error):
    """The kind of a sim86 error, from its class and status, then its words."""
    import sim86
    from sim86 import ApiError, AuthError, RunEnded

    text = str(error)
    low = text.lower()
    if isinstance(error, AuthError):
        return "no_key" if low.startswith("no api key") else "auth"
    # Newer packages name these; older ones say it in words.
    refused = getattr(sim86, "CircuitRefused", None)
    if refused is not None and isinstance(error, refused):
        return "board"
    out_of_credits = getattr(sim86, "OutOfCredits", None)
    if out_of_credits is not None and isinstance(error, out_of_credits):
        return "credits"
    if any(word in low for word in ("credit", "balance", "quota", "payment")):
        return "credits"
    if isinstance(error, ApiError):
        if error.status == 426:
            return "version"
        if error.status == 402:
            return "credits"
        if error.status in (502, 503, 504) or "no simulator came free" in low:
            return "busy"
        return "api"
    if isinstance(error, RunEnded):
        return "ended"
    if "no-capacity" in low or "no capacity" in low:
        return "busy"
    if low.startswith("run refused"):
        return "refused"
    if "not a format" in low:
        return "image"
    return "api"


def level_of(state):
    return {LOW: 0, HIGH: 1}.get(state)


class Reader:
    """Every edge on one net from 0 to end_ns, read a piece at a time
    while sim86 still holds it. A stretch that changes too often to read
    edge by edge, or that sim86 no longer holds, is kept as lost: its
    span and how many changes sim86 counted in it, when it says."""

    def __init__(self, run, pin, end_ns, max_reads=MAX_READS, gate=None, kind="record"):
        self.run, self.pin, self.end_ns = run, pin, end_ns
        # A live run's reads wait for room at its Gate.
        self.gate, self.kind = gate, kind
        self.reads = 0
        self.max_reads = max_reads
        # In time order: ("edges", a, b, trace) or ("lost", a, b, changes).
        self.pieces = []
        # Where its reads ran out, if they did: nothing past it was read.
        self.ran_out = None
        # Read in full up to here.
        self.read_to = 0

    def incomplete(self, why):
        return Failed("incomplete", f"{self.pin}: {why}")

    def trace(self, wire):
        trace = (wire or {}).get("wireTrace")
        if not isinstance(trace, dict) or "mode" not in trace:
            raise self.incomplete("sim86 returned no digital trace for this net")
        return trace

    def window(self, a, b):
        """The net's trace over a..b, read back from the run."""
        self.reads += 1
        observe = getattr(self.run, "_observe", None)
        if observe is None:
            raise self.incomplete("this sim86 package cannot read a recording in slices")
        for attempt in range(3):
            if self.gate is not None:
                self.gate.read(self.kind)
            try:
                snapshot = observe(b - a, end_ns=b)
                break
            except Exception as e:  # noqa: BLE001 - one too many is asked again
                if self.gate is None or not limited(e) or attempt == 2:
                    raise
        wire = next((w for w in snapshot.get("wires", []) if w.get("id") == self.pin), None)
        return self.trace(wire)

    def exact(self, trace, a, b):
        return (
            trace.get("mode") == "exact"
            and not trace.get("buckets")
            and int(trace.get("fromNs", a)) <= a
            and int(trace.get("toNs", b)) >= b
            and int(trace.get("exactFromNs") or 0) <= a
            and int(trace.get("availableFromNs") or 0) <= a
        )

    def lose(self, a, b, changes):
        if b > a:
            self.pieces.append(("lost", a, b, changes))

    def buckets(self, trace, a, b):
        """The trace's buckets inside a..b: (start, stop, changes, dense),
        each clipped to a..b with its count cut to the share inside; None
        when a bucket does not say."""
        out = []
        for bucket in trace.get("buckets") or []:
            changes = bucket.get("changes")
            start, stop = bucket.get("fromNs"), bucket.get("toNs")
            if not isinstance(changes, int) or start is None or stop is None:
                return None
            start, stop = int(start), int(stop)
            width = stop - start
            lo, hi = max(a, start), min(b, stop)
            if hi <= lo or width <= 0:
                continue
            dense = changes >= DENSE_MIN and changes * 1_000_000 > DENSE_PER_MS * width
            if hi - lo < width:
                changes = changes * (hi - lo) // width
            out.append((lo, hi, changes, dense))
        return out or None

    def cuts(self, buckets, a, b):
        """Where to cut a..b so each piece holds few enough edges."""
        points = []
        held = 0
        for start, stop, changes, _ in buckets or []:
            if changes > EDGES_PER_SLICE:
                # One busy bucket: close what is held, then cut it evenly.
                if held and start > a:
                    points.append(start)
                pieces = changes // EDGES_PER_SLICE + 1
                step = max(1, (stop - start) // pieces)
                points.extend(range(start + step, stop, step))
                points.append(stop)
                held = 0
            elif held + changes > EDGES_PER_SLICE:
                points.append(start)
                held = changes
            else:
                held += changes
        points = sorted({p for p in points if a < p < b})
        if not points:
            step = max(1, (b - a) // 8)
            points = list(range(a + step, b, step))
        return [a] + points + [b]

    def read(self, a, b):
        if b <= a:
            return
        if self.reads >= self.max_reads:
            if self.ran_out is None:
                self.ran_out = a
            self.lose(a, b, None)
            return
        trace = self.window(a, b)
        held_from = int(trace.get("availableFromNs") or 0)
        if held_from > a:
            # Gone: sim86 keeps the last 10 s of a net.
            self.lose(a, min(b, held_from), None)
            self.read(min(b, held_from), b)
            return
        if self.exact(trace, a, b):
            self.pieces.append(("edges", a, b, trace))
            return
        buckets = self.buckets(trace, a, b)
        if b - a <= MIN_SLICE_NS:
            self.lose(a, b, sum(c for _, _, c, _ in buckets) if buckets else None)
            return
        if buckets is None or any(stop - start >= b - a for start, stop, _, _ in buckets):
            # Nothing to cut by: even pieces.
            bounds = self.cuts(None, a, b)
            for lo, hi in zip(bounds, bounds[1:]):
                self.read(lo, hi)
            return
        # Runs of quiet buckets, read edge by edge, and of busy ones, kept
        # as lost but for the first and the last, read finer so the
        # stretch starts and ends where the net does.
        runs = []
        for bucket in buckets:
            if runs and runs[-1][0] == bucket[3]:
                runs[-1][1].append(bucket)
            else:
                runs.append((bucket[3], [bucket]))
        for dense, run in runs:
            start, stop = run[0][0], run[-1][1]
            if not dense:
                bounds = self.cuts(run, start, stop)
                for lo, hi in zip(bounds, bounds[1:]):
                    self.read(lo, hi)
                continue
            for i, (lo, hi, changes, _) in enumerate(run):
                if (i == 0 or i == len(run) - 1) and hi - lo > EDGE_NS:
                    self.read(lo, hi)
                else:
                    self.lose(lo, hi, changes)

    def upto(self, b):
        """Read on from where the last read stopped, to b."""
        b = min(b, self.end_ns)
        while self.read_to < b:
            stop = min(b, self.read_to + CHUNK_NS)
            self.read(self.read_to, stop)
            self.read_to = stop

    def joined(self):
        initial = None
        level = None
        seen = set()
        out = []
        lost = []
        after_lost = None
        for kind, a, b, data in self.pieces:
            if kind == "lost":
                if lost and lost[-1][1] == a and b - lost[-1][0] <= LOST_JOIN_NS:
                    last = lost[-1]
                    known = [c for c in (last[2], data) if c is not None]
                    lost[-1] = [last[0], b, sum(known) if known else None]
                else:
                    lost.append([a, b, data])
                after_lost = b
                continue
            trace = data
            start = level_of(trace.get("initialState"))
            if not out and level is None and after_lost is None:
                initial = start
            if after_lost is not None:
                # What the net did in a lost stretch is not known, but the
                # level it came out of it at is.
                if start is not None and start != level:
                    out.append([after_lost, start])
                    level = start
                after_lost = None
            elif start is not None and level is not None and start != level:
                # A lost or doubled edge where two slices meet shows here:
                # the level a slice starts at is the one the last ended at.
                raise self.incomplete(f"the slices of the recording do not join at {a} ns")
            if level is None:
                level = start
            for edge in trace.get("edges") or []:
                t = int(edge.get("timeNs", -1))
                if t < a or t > b or t > self.end_ns:
                    continue
                new = level_of(edge.get("state"))
                if new is None or (t, new) in seen:
                    continue
                seen.add((t, new))
                if new != level:
                    out.append([t, new])
                    level = new
        if any(x[0] > y[0] for x, y in zip(out, out[1:])):
            raise self.incomplete("the edges did not come back in time order")
        answer = {"initial": initial, "edges": out, "reads": self.reads}
        if lost:
            answer["lost"] = lost
        return answer


def opened(request):
    """The request's board with the program in it, the client, the
    inputs the board's parts start with, and which of those inputs are
    set by an event."""
    from sim86 import Client, check_board, load_board

    try:
        board = load_board(request["board"], firmware_overrides=request.get("firmware") or {})
    except Exception as e:  # noqa: BLE001 - a board file sim86 cannot read
        raise Failed("board", str(e))
    client = Client()
    starts = starting(board, client)
    setting(request, board, client, starts)
    problems = check_board(board, client)
    if problems:
        text = "; ".join(str(p) for p in problems)
        raise Failed("image" if "not a format" in text or "firmware" in text.lower() else "board", text)
    inputs = by_part(board, client)
    renamed(request.get("scenario"), inputs)
    return board, client, starts, inputs


def renamed(scenario, inputs):
    """The scenario's sets of an input by its old name, set by its new one;
    a set to null (nothing to sense) as the event the catalog names for it,
    as a live set to null is sent."""
    for event in (scenario or {}).get("events") or []:
        env = event.get("env") if isinstance(event, dict) else None
        if isinstance(env, dict) and "input" in env:
            specs = inputs.get(env.get("part")) or {}
            env["input"] = named(specs, str(env["input"]))
            spec = specs.get(env["input"]) or {}
            if env.get("value") is None and (spec.get("null_event") or spec.get("event")):
                part, name = env["part"], env.pop("input")
                env.pop("value", None)
                env["action"] = action_of(inputs, part, name, None)


def catalog(client, kind):
    """What sim86's catalog says of a part type: its name, inputs,
    description and pins. Kept a day beside the helper; a failed look is
    not kept."""
    path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "catalog-cache.json")
    key = f"{getattr(client, 'api_url', '')}|{kind}"
    try:
        with open(path, encoding="utf-8") as f:
            cache = json.load(f)
    except (OSError, ValueError):
        cache = {}
    if not isinstance(cache, dict):
        cache = {}
    hit = cache.get(key)
    if isinstance(hit, dict) and isinstance(hit.get("entry"), dict):
        if 0 <= time.time() - float(hit.get("at") or 0) < CATALOG_S:
            return hit["entry"]
    full = client.component(kind)
    entry = {k: full[k] for k in ("name", "inputs", "description") if k in full}
    entry["pins"] = [
        {"name": p.get("name"), "signal": p.get("signal")} for p in full.get("pins") or [] if isinstance(p, dict)
    ]
    cache[key] = {"at": time.time(), "entry": entry}
    try:
        kept = f"{path}.{os.getpid()}"
        with open(kept, "w", encoding="utf-8") as f:
            json.dump(cache, f)
        os.replace(kept, path)
    except OSError:
        pass
    return entry


def actions_of(text):
    """The events a part takes, from its catalog description ("Events:
    'pressed', 'released'."): the catalog names them nowhere else."""
    found = re.search(r"\bEvents?:\s*(.*?)(?:\.\s|\.$|$)", text or "", re.S)
    if not found:
        return []
    return list(dict.fromkeys(re.findall(r"'([A-Za-z_][A-Za-z0-9_]*)'", found.group(1))))


def event_inputs(kind, text):
    """The input a part takes as an event of one number, from its catalog
    description ('Event: {"distance_cm": 2..400} sets the target,
    {"distance_cm": null} removes it'): the catalog says it nowhere else.
    Shaped as the catalog's inputs are, with "event": True."""
    number = r"(-?\d+(?:\.\d+)?)"
    found = re.search(
        r'\bEvents?:\s*\{\s*"([A-Za-z_][A-Za-z0-9_]*)"\s*:\s*' + number + r"\s*\.\.\s*" + number + r"\s*\}",
        text or "",
    )
    if not found:
        return []
    name, lo, hi = found.groups()
    whole = "." not in lo and "." not in hi
    lo, hi = (int(lo), int(hi)) if whole else (float(lo), float(hi))
    head, _, end = name.rpartition("_")
    unit = end if head and end.lower() in UNITS else ""
    words = (head if unit else name).replace("_", " ").strip()
    spec = {"name": name, "label": words[:1].upper() + words[1:], "unit": unit, "min": lo, "max": hi, "event": True}
    if whole:
        spec["step"] = 1
    if re.search(r'\{\s*"' + re.escape(name) + r'"\s*:\s*null\s*\}', text):
        spec["nullable"] = True
    default = EVENT_DEFAULTS.get(kind, {}).get(name)
    if default is not None:
        spec["default"] = default
    return [spec]


def inputs_of(kind, entry):
    """A part's inputs, by name: the catalog's, and the one its event sets.
    A catalog input whose old name (RENAMED) is the event's is that input,
    listing the old name in "was"; it may be null when the description
    says the event takes null, by its name, an old one or its name with a
    unit, sent then as that event ("null_event")."""
    text = (entry or {}).get("description") or ""
    specs = {
        str(s["name"]): dict(s) for s in (entry or {}).get("inputs") or [] if isinstance(s, dict) and s.get("name")
    }
    for old, new in RENAMED.get(kind, {}).items():
        if new in specs and old not in specs:
            specs[new].setdefault("was", []).append(old)
    for name, spec in specs.items():
        # The event may name the input with its unit ("distance_cm").
        units = [f"{name}_{unit}" for unit in sorted(UNITS)]
        for event in [name] + spec.get("was", []) + units:
            if re.search(r'\{\s*"' + re.escape(event) + r'"\s*:\s*null\s*\}', text):
                spec["nullable"], spec["null_event"] = True, event
                break
    for spec in event_inputs(kind, text):
        if named(specs, spec["name"]) not in specs:
            specs[spec["name"]] = spec
    return specs


def named(specs, name):
    """The name a part's input has in `specs`: `name`, or the input that
    lists it as its old name."""
    if name in specs:
        return name
    for real, spec in specs.items():
        if name in spec.get("was", []):
            return real
    return name


def by_part(board, client):
    """The inputs of each of the board's parts, {part: {name: spec}}; a
    part the catalog does not answer for has none."""
    found = {}
    for part in board.parts:
        try:
            entry = catalog(client, part.type)
        except Exception:  # noqa: BLE001 - set as sim86 takes inputs then
            continue
        found[part.id] = inputs_of(part.type, entry)
    return found


def action_of(inputs, part, name, value):
    """The event that sets a part's input (`inputs` as `by_part` gives
    them): its own event when the part takes it so, null by the event the
    catalog names for it, else sim86's `input:name=value`."""
    specs = inputs.get(part) or {}
    name = named(specs, name)
    spec = specs.get(name) or {}
    if spec.get("event"):
        return json.dumps({name: value})
    if value is None and spec.get("null_event"):
        return json.dumps({spec["null_event"]: None})
    values = value if isinstance(value, list) else [value]
    return f"input:{name}=" + ",".join(str(v) for v in values)


def set_input(run, inputs, part, name, value):
    """Set a part's input, at once."""
    run.event(part, action_of(inputs, part, name, value))


def wrong_input(specs, name, value):
    """What is wrong with setting input `name` to `value`, by the catalog's
    inputs of the part (`specs`, by name); None when nothing is. Said with
    the name as it was written."""
    spec = specs.get(named(specs, name))
    if spec is None:
        return f"there is no input {name!r}; it has {', '.join(sorted(specs)) or 'none'}"
    if value is None and spec.get("nullable"):
        return None
    if spec.get("event") and isinstance(value, list):
        return f"{name} is one number"
    values = value if isinstance(value, list) else [value]
    if not values or not all(isinstance(v, (int, float)) and not isinstance(v, bool) for v in values):
        return f"{name} is a number"
    lo, hi = spec.get("min"), spec.get("max")
    if any((lo is not None and v < lo) or (hi is not None and v > hi) for v in values):
        return f"{name} is from {lo} to {hi}"
    return None


def starting(board, client):
    """The inputs each part starts with, {part: {name: value}}: its
    config.inputs, taken out of the config sim86 is sent and checked
    against the catalog when the catalog answers."""
    starts = {}
    for part in board.parts:
        config = part.config if isinstance(part.config, dict) else {}
        inputs = config.pop("inputs", None)
        if inputs is None:
            continue
        if not isinstance(inputs, dict):
            raise Failed("board", f"{part.id} config.inputs: write it as {{\"name\": value}}")
        try:
            entry = catalog(client, part.type)
        except Exception:  # noqa: BLE001 - unchecked then, as sim86 takes it
            entry = None
        specs = inputs_of(part.type, entry or {})
        for name, value in inputs.items():
            problem = wrong_input(specs, str(name), value) if entry is not None else None
            if problem:
                raise Failed("board", f"{part.id} config.inputs: {problem}")
            starts.setdefault(part.id, {})[named(specs, str(name))] = value
    return starts


def setting(request, board, client, starts):
    """Check the inputs check.yaml sets against the catalog, and add the
    ones at 0 ms to `starts`."""
    types = {part.id: part.type for part in board.parts}
    for item in request.get("set") or []:
        pin, part, name, value = item.get("pin"), item.get("part"), str(item.get("input")), item.get("value")
        if part not in types:
            raise Failed("setup", f"{pin}: the board has no part {part}")
        try:
            entry = catalog(client, types[part])
        except Exception:  # noqa: BLE001 - unchecked then, as sim86 takes it
            entry = None
        specs = inputs_of(types[part], entry or {})
        problem = wrong_input(specs, name, value) if entry is not None else None
        if problem:
            raise Failed("setup", f"{pin}: {problem}")
        if not item.get("at_ms"):
            starts.setdefault(part, {})[named(specs, name)] = value


def start_inputs(run, starts, inputs):
    """Set the inputs the parts start with, on a board paused at 0."""
    for part, values in starts.items():
        for name, value in values.items():
            set_input(run, inputs, part, name, value)


def onboard(entry):
    """The LEDs and buttons on the programmed part's own board, from its
    catalog description ("the user LED LD2 is PA5, the user button B1 is
    PC13 (low when pressed)"): the catalog names them nowhere else."""
    found = []
    pattern = r"\b(LED|button)\s+([A-Za-z][A-Za-z0-9_]*)\s+is\s+(P[A-Z]\d{1,2})\b(\s*\(low when pressed\))?"
    for kind, name, pin, low in re.findall(pattern, (entry or {}).get("description") or ""):
        item = {"kind": kind.lower(), "name": name, "pin": pin}
        if low:
            item["active_low"] = True
        found.append(item)
    return found


class Shows:
    """What the request's "data_parts" show while the board runs: each
    part's state as sim86 sends it (a frame of changes, every 35 ms or so
    while it changes), said whole each time it is new. Only the followed
    run's: none of a run replaced."""

    def __init__(self, parts, keep=(), quiet=False, fields=None):
        # "state_fields": {part: [field]}, the fields of a part's state the
        # checks read. Its parts are kept too, with those fields whole
        # (a field is a key, or a dotted path whose first key is kept).
        self.fields = {}
        for part, names in (fields or {}).items():
            self.fields[str(part)] = {str(n).split(".")[0] for n in names or []}
        self.keep = set(keep) | set(self.fields)
        self.parts = set(parts) | self.keep
        self.quiet = quiet
        self.lock = threading.Lock()
        self.run = None
        self.state = {}
        # Of the parts in `keep` (what the checks look at), each state
        # with its time, for the recording: {part: [[t_ms, state]]}.
        self.kept = {}

    def follow(self, run):
        with self.lock:
            self.run, self.state, self.kept = run, {}, {}
        for part in sorted(self.parts):
            try:
                run._send({"type": "subscribe", "component": part})
            except Exception:  # noqa: BLE001 - what a part shows is a nicety
                pass

    def heard(self, run, frame):
        if frame.get("type") != "data" or str(frame.get("ch", "")) not in self.parts:
            return
        part = str(frame["ch"])
        with self.lock:
            if run is not self.run:
                return
            for sample in frame.get("samples") or []:
                try:
                    t, value = float(sample[0]), sample[1]
                except (TypeError, ValueError, IndexError):
                    continue
                if value is None:
                    # sim86 sends a part's state, then a lone null a frame
                    # later (a MAX7219, 18 ms on): not a state of its own.
                    continue
                state = dict(self.state.get(part, {}))
                if isinstance(value, dict):
                    state.update(value)
                else:
                    state = {"value": value}
                if state != self.state.get(part):
                    self.state[part] = state
                    if part in self.keep:
                        wanted = self.fields.get(part, ())
                        kept = {
                            k: v
                            for k, v in state.items()
                            if k not in ("display_buffer", "text") or k in wanted
                        }
                        self.kept.setdefault(part, []).append([t, kept])
                    if not self.quiet:
                        say({"ev": "data", "part": part, "t_ms": t, "state": state})

    def upto(self, end_ns):
        """What the kept parts showed up to end_ns, for a recording."""
        with self.lock:
            return {part: [s for s in states if s[0] * 1e6 <= end_ns] for part, states in self.kept.items()}

    def leave(self):
        with self.lock:
            self.run = None


def part_controls(board, client, starts):
    """Each part the page can change while the board runs: its inputs,
    with the catalog's ranges and the value each starts at, and the
    events it takes. A part the catalog does not answer for has none."""
    parts = []
    for part in board.parts:
        try:
            entry = catalog(client, part.type)
        except Exception:  # noqa: BLE001 - controls are a nicety
            continue
        controls = []
        for name, spec in inputs_of(part.type, entry).items():
            start = starts.get(part.id) or {}
            if spec.get("event") and name not in start and "default" not in spec:
                # What it senses until set is not known: never shown wrong.
                continue
            control = {"kind": "input", "name": name}
            for key in ("label", "unit", "min", "max", "step", "widget", "axes", "advanced", "nullable", "was"):
                if spec.get(key) is not None:
                    control[key] = spec[key]
            control["value"] = start.get(name, spec.get("default"))
            controls.append(control)
        actions = actions_of(entry.get("description"))
        if actions:
            controls.append({"kind": "action", "name": "events", "actions": actions})
        if controls:
            label = getattr(part, "label", None) or entry.get("name") or part.id
            parts.append({"id": part.id, "label": str(label), "type": part.type, "controls": controls})
    return parts


def start_typing(run, request):
    """Plan the text check.yaml types, on a board paused at 0: a drive of
    each step's net from its time on, with ter's levels."""
    for item in request.get("type") or []:
        steps = [(int(ns), str(level)) for ns, level in item["steps"]]
        try:
            run.schedule("drive", item["net"], steps, at=f"{int(item['at_ms'])}ms")
        except Exception as e:  # noqa: BLE001 - said as the setup's problem
            raise Failed("setup", f"{item.get('pin')}: sim86 would not drive {item['net']}: {e}")


def observe(run, pins):
    """Have sim86 record these nets from now: `observe` in newer packages,
    `watch` in older ones."""
    with warnings.catch_warnings():
        warnings.simplefilter("ignore")
        (getattr(run, "observe", None) or run.watch)(*pins)


def record(request):
    """A run of the board from 0 to the check's timeout, read as it goes.

    The board runs free (sim86's `until` runs a busy board far slower
    than it runs on its own) and is paused once it is past the timeout;
    sim86's time limit stays the outer bound. With "stream" in the
    request, each piece read is said as a "part" line, and ter can say
    "stop" once its checks are decided: the answer is then the recording
    as far as it was read, with "cut": "checked". A run sim86 ended
    before the timeout is answered the same way, with "cut": "limit"."""
    from sim86 import Run

    timeout_ms = int(request["timeout_ms"])
    end_ns = timeout_ms * 1_000_000
    watch = list(request.get("watch") or [])
    stream = bool(request.get("stream"))
    told = Told() if stream else None
    if told is not None:
        told.start()
    board, client, starts, inputs = opened(request)
    if told is not None:
        told.inputs = inputs
        if told.stop.is_set():
            raise Failed("stopped", "ter stopped the run before it started")

    started = time.monotonic()
    with warnings.catch_warnings():
        warnings.simplefilter("ignore")
        run = Run.start(
            board, client,
            duration=None,
            realtime=float(request.get("realtime_ms") or 120_000),
            scenario=request.get("scenario") or None,
            paused=True,
        )
    if told is not None:
        told.attach(run)
    shows = Shows([], request.get("display_parts") or [], quiet=True, fields=request.get("state_fields"))
    if shows.parts:
        run._frame_listener = lambda frame: shows.heard(run, frame)
    try:
        halt = run.status()
        answer = {"run": run.id, "started_ns": halt.time_ns, "paused_at_start": bool(halt.paused)}
        if not halt.paused or halt.time_ns != 0:
            # Nothing before this moment was recorded: not a run to judge.
            return answer
        start_inputs(run, starts, inputs)
        start_typing(run, request)
        if watch:
            observe(run, watch)
        if shows.parts:
            shows.follow(run)
        readers = {pin: Reader(run, pin, end_ns) for pin in watch}
        read_to = 0
        part = None
        cut = None
        paused = False
        said_at = time.monotonic()
        run.resume()
        while read_to < end_ns:
            if told is not None:
                if told.stop.wait(POLL_S):
                    cut = "checked"
                    break
            else:
                time.sleep(POLL_S)
            try:
                if not paused:
                    now_ns = run.status().time_ns
                    if now_ns >= end_ns:
                        run.pause()
                        paused = True
                # Read a little behind a running board, while sim86 still
                # holds every piece.
                ready = end_ns if paused else min(end_ns, now_ns - TAIL_NS)
                wall = time.monotonic()
                if ready > read_to and (paused or ready - read_to >= READ_AHEAD_NS or wall - said_at >= PART_EVERY_S):
                    for reader in readers.values():
                        reader.upto(ready)
                    read_to = ready
                    said_at = wall
                    if read_to < end_ns:
                        part = recording(run, watch, read_to, {pin: r.joined() for pin, r in readers.items()}, "part", shows=shows)
                        if stream:
                            say(part)
            except Failed:
                raise
            except Exception:
                # A run stopped, or ended by sim86's limit, under a request.
                if told is not None and told.stop.is_set():
                    cut = "checked"
                    break
                if run.ended is not None:
                    cut = "limit"
                    break
                raise
            if read_to < end_ns and run.ended is not None:
                cut = "checked" if told is not None and told.stop.is_set() else "limit"
                break
        if cut is not None:
            if part is None:
                if cut == "checked":
                    raise Failed("stopped", "ter stopped the run before any of it was read")
                raise Failed("ended", f"the run ended ({run.ended}) before any of it was read")
            answer.update({k: v for k, v in part.items() if k != "ev"})
            answer["cut"] = cut
        else:
            answer.update({k: v for k, v in recording(
                run, watch, end_ns, {pin: r.joined() for pin, r in readers.items()}, "recording", shows=shows
            ).items() if k != "ev"})
        answer["wall_s"] = round(time.monotonic() - started, 1)
        return answer
    finally:
        try:
            run.stop()
        except Exception:
            pass


OUT = threading.Lock()


def say(event):
    with OUT:
        sys.stdout.write(json.dumps(event) + "\n")
        sys.stdout.flush()


class Told(threading.Thread):
    """Sets `stop` and stops the run when ter says so, or is no longer
    there to say it. It stops the run itself, from this thread, so a main
    loop that is waiting on sim86 does not keep the run going."""

    def __init__(self):
        super().__init__(daemon=True)
        self.stop = threading.Event()
        self.lock = threading.Lock()
        self.sim_run = None
        # The id of a reset ter asked for, until the main loop does it.
        self.reset = None
        # The board's parts' inputs, {part: {name: spec}}.
        self.inputs = {}
        # Whether ter has paused the board.
        self.paused = False
        # The board time last seen: (run, t_ns, time.monotonic() then).
        self.seen = None
        self.worker = Worker(self)
        self.worker.start()

    def attach(self, sim_run):
        """The run to stop, once it exists: at once if ter said so already."""
        with self.lock:
            self.sim_run = sim_run
        if self.stop.is_set():
            self.end()

    def end(self):
        with self.lock:
            sim_run, self.sim_run = self.sim_run, None
        if sim_run is not None:
            try:
                sim_run.client.stop_run(sim_run.id)
            except Exception:
                pass

    def saw(self, run, t_ns, at=None):
        """`run` was at `t_ns` just now, or at `at` on the monotonic clock."""
        self.seen = (run, int(t_ns), time.monotonic() if at is None else at)

    def board_ns(self, run):
        """Where `run` is now, as far as ter can tell without asking: the
        time last seen, on by the wall clock since (a board never runs
        faster than that); asked of sim86 before it was seen."""
        seen = self.seen
        if seen is None or seen[0] is not run:
            self.saw(run, run.status().time_ns)
            seen = self.seen
        return seen[1] + int((time.monotonic() - seen[2]) * 1e9)

    def detach(self):
        """The run is being replaced: nothing to stop from here meanwhile."""
        with self.lock:
            self.sim_run = None

    def take_reset(self):
        with self.lock:
            asked, self.reset = self.reset, None
            # The new run runs, whatever the old one did.
            if asked is not None:
                self.paused = False
        return asked

    def run(self):
        try:
            for line in sys.stdin:
                text = line.strip()
                if text == "stop":
                    break
                if text.startswith("{"):
                    self.command(text)
        finally:
            self.stop.set()
            self.end()

    def command(self, text):
        """Hand what ter asked to the worker, which does it in the order
        asked and answers under the same id; this thread reads on, so a
        stop is never held up behind a press."""
        try:
            asked = json.loads(text)
        except ValueError:
            return
        if not isinstance(asked, dict):
            return
        with self.lock:
            sim_run = self.sim_run
            # The main loop owns the run, so it makes the new one.
            if asked.get("do") == "reset" and sim_run is not None and self.reset is None:
                self.reset = asked.get("id")
                return
        if sim_run is None:
            say({"ev": "refused", "message": "the run has not started", "id": asked.get("id")})
            return
        self.worker.put(sim_run, asked)


# A press sent to a running board is done this far past the board time
# ter last saw, so sim86 has it before the board gets there: sim86 runs
# some 200 ms ahead of the time it says, and a press sent closer than that
# is done late. Measured on sim86 0.2.2 from the last look: on time from
# 230 ms on, now and then late from 250 ms when the network is slow.
LEAD_NS = 300_000_000
# The longest wait between two presses that keeps its length on the board:
# a press asked for this soon after the last is done as much later on the
# board, so a tap the page sends as a press and its let go keeps its length.
CHAIN_S = 1.0


class Worker(threading.Thread):
    """Does what ter asks of a running board, in the order it asked, on the
    run it was asked of (a reset does not move what was asked of the old
    board onto the new one).

    An input or an event for a board that runs is never a pause: it is
    sent to the running board as a plan of sim86's, done at a board time
    LEAD_NS past the time last seen (or as long after the last press as
    the page asked for it after that one), and answered with the time
    sim86 says it did it at. One sim86 does not take as a plan is sent to
    the board paused for it, as before. A board ter paused stays paused:
    sent there, it takes hold at the time the board holds."""

    def __init__(self, told):
        super().__init__(daemon=True)
        self.told = told
        self.cond = threading.Condition()
        self.jobs = []
        # The last press scheduled: (run, when it was asked, board time).
        self.chain = None
        self.lock = threading.Lock()
        # Answers waiting for sim86 to do their plan, {(run, plan): answer},
        # and the times of plans done before their answer was waiting.
        self.waiting = {}
        self.early = {}
        # The plans of presses, {(run, plan)}: not the check's.
        self.mine = set()

    def put(self, sim_run, asked):
        with self.cond:
            self.jobs.append((time.monotonic(), sim_run, asked))
            self.cond.notify()

    def run(self):
        while True:
            with self.cond:
                while not self.jobs:
                    self.cond.wait()
                arrived, sim_run, asked = self.jobs.pop(0)
            try:
                answer = self.do(sim_run, asked, arrived)
            except Exception as e:  # noqa: BLE001 - a refusal is an answer, never the end
                answer = {"ev": "refused", "message": str(e) or type(e).__name__}
            if answer is not None:
                answer["id"] = asked.get("id")
                say(answer)

    def do(self, run, asked, arrived):
        """One thing ter asks of a running board, done; None when its answer
        comes later."""
        told = self.told
        what = asked.get("do")
        if what in ("pause", "resume"):
            halt = run.pause() if what == "pause" else run.resume()
            told.paused = what == "pause"
            told.saw(run, halt.time_ns)
            self.chain = None
            return {"ev": what + "d", "t_ns": halt.time_ns}
        if what == "type":
            return self.typing(run, asked)
        if what == "input":
            part = str(asked["part"])
            action = action_of(told.inputs, part, str(asked["name"]), asked["value"])
        elif what == "action":
            part, action = str(asked["part"]), str(asked["action"])
        else:
            raise Failed("internal", f"the helper cannot {what!r}")
        if told.paused:
            t_ns = run.status().time_ns
            run.event(part, action)
            return {"ev": what, "t_ns": t_ns}
        last = self.chain
        if last is not None and last[0] is run and arrived - last[1] <= CHAIN_S:
            t_ns = last[2] + int((arrived - last[1]) * 1e9)
        else:
            t_ns = told.board_ns(run) + LEAD_NS
        # Whole ms, as the page shows them.
        t_ns = -(-t_ns // 1_000_000) * 1_000_000
        self.chain = (run, arrived, t_ns)
        answer = {"ev": what, "id": asked.get("id")}
        threading.Thread(target=self.send, args=(run, part, action, t_ns, answer), daemon=True).start()
        return None

    def send(self, run, part, action, t_ns, answer):
        """Have sim86 do `action` at `t_ns`, and answer once it says it did."""
        try:
            reply = run._request(
                {"type": "schedule", "op": "add", "plan": {
                    "env": {"component": part, "steps": [[0, action]]},
                    "start": {"timeNs": t_ns}, "everyNs": None, "pause": False}},
                "schedule", timeout=30)
            plan = (run, int(reply["plan"]))
        except Exception:  # noqa: BLE001 - sent to the board paused instead
            try:
                answer["t_ns"] = self.held(run, part, action)
            except Exception as e:  # noqa: BLE001 - a refusal is an answer
                answer = {"ev": "refused", "message": str(e) or type(e).__name__, "id": answer["id"]}
            say(answer)
            return
        with self.lock:
            self.mine.add((run.id, plan[1]))
            at_ns = self.early.pop(plan, None)
            if at_ns is None:
                self.waiting[plan] = answer
                return
        answer["t_ns"] = at_ns
        say(answer)

    def typing(self, run, asked):
        """Plan a drive of the net with ter's levels: on a paused board from
        the time it holds, on a running one a little past the time last
        seen. Answered "type" once sim86 says it started it."""
        net = str(asked["net"])
        steps = [(int(ns), str(level)) for ns, level in asked["steps"]]
        if self.told.paused:
            t_ns = run.status().time_ns
        else:
            t_ns = self.told.board_ns(run) + LEAD_NS
        # Whole ms, as the page shows them.
        t_ns = -(-t_ns // 1_000_000) * 1_000_000
        plan = (run, run.schedule("drive", net, steps, at=f"{t_ns // 1_000_000}ms"))
        answer = {"ev": "type", "id": asked.get("id")}
        if self.told.paused:
            with self.lock:
                self.mine.add((run.id, plan[1]))
            answer["t_ns"] = t_ns
            return answer
        with self.lock:
            self.mine.add((run.id, plan[1]))
            at_ns = self.early.pop(plan, None)
            if at_ns is None:
                self.waiting[plan] = answer
                return None
        answer["t_ns"] = at_ns
        return answer

    def heard(self, run, frame):
        """A frame of `run`, as sim86 sends it: a plan done answers its press,
        a drive started answers its typing."""
        if frame.get("type") != "fault_event" or frame.get("event") not in ("acted", "applied"):
            return
        try:
            plan, at_ns = (run, int(frame["plan"])), int(frame["atNs"])
        except (KeyError, TypeError, ValueError):
            return
        with self.lock:
            answer = self.waiting.pop(plan, None)
            if answer is None:
                self.early[plan] = at_ns
                return
        answer["t_ns"] = at_ns
        say(answer)

    def held(self, run, part, action):
        """Send to the board paused, where it takes hold at exactly the time
        the board is paused at, and the board runs on unless ter paused it."""
        t_ns = run.pause().time_ns
        try:
            run.event(part, action)
        finally:
            if not self.told.paused:
                run.resume()
        return t_ns


class Lines:
    """A live run's serial lines, each said once and in order: as sim86
    sends them (the package's `on_line`, called from its own thread) and
    at every look, for a package that does not send them. Only the
    followed run's lines are said: none of a run replaced or ended."""

    def __init__(self):
        self.lock = threading.Lock()
        self.run = None
        self.said = 0

    def follow(self, run):
        """Say `run`'s lines from its first one on."""
        with self.lock:
            self.run, self.said = run, 0
        on_line = getattr(run, "on_line", None)
        if on_line is not None:
            on_line(lambda _line: self.heard(run))
        self.heard(run)

    def heard(self, run):
        """`run` printed: say what it printed since the last line said."""
        with self.lock:
            if run is self.run:
                self.new()

    def leave(self):
        """Say what the run printed so far, then nothing more of it."""
        with self.lock:
            if self.run is not None:
                self.new()
            self.run = None

    def new(self):
        # sim86's thread calls this: a failure here must not end its
        # reading of the run.
        try:
            lines = self.run.serial.lines
            for line in lines[self.said:]:
                say({"ev": "serial", "t_ms": float(line.t), "source": str(line.source), "line": str(line.line)})
            self.said = len(lines)
        except Exception:  # noqa: BLE001 - a line not said is not the end of the run
            pass


def analog_nets(board, client, pins):
    """Which of these nets are analog: the net a wire joins it to holds a
    pin of a part that senses a continuous input (a potentiometer's
    position, a light or temperature sensor) and has no supply pin of its
    own, so the net carries the part's voltage rather than a digital
    signal. A part with a supply pin speaks a protocol; a divider of plain
    resistors is not told from a digital net."""
    parent = {}

    def find(x):
        parent.setdefault(x, x)
        while parent[x] != x:
            parent[x] = parent[parent[x]]
            x = parent[x]
        return x

    for a, b in getattr(board, "wires", None) or []:
        ra, rb = find(f"{a[0]}.{a[1]}"), find(f"{b[0]}.{b[1]}")
        if ra != rb:
            parent[ra] = rb
    sensing = set()
    for part in board.parts:
        try:
            entry = catalog(client, part.type)
        except Exception:  # noqa: BLE001 - an unknown part is not analog
            continue
        if any(is_power(p.get("name")) for p in entry.get("pins") or [] if isinstance(p, dict)):
            continue
        continuous = [
            spec for spec in entry.get("inputs") or []
            if isinstance(spec, dict)
            and isinstance(spec.get("min"), (int, float))
            and isinstance(spec.get("max"), (int, float))
            and not spec.get("widget")
            and not spec.get("axes")
            and not spec.get("event")
        ]
        if continuous:
            sensing.add(part.id)
    found = set()
    for pin in pins:
        if pin not in parent:
            continue
        root = find(pin)
        if any(find(other) == root and other.split(".", 1)[0] in sensing for other in list(parent)):
            found.add(pin)
    return found


class Gate:
    """The observations a run is sent, one fewer than sim86 takes in any
    OBSERVE_S. A look leaves only when there is room and is otherwise left
    out (the next one reaches back further); a read waits for room, the
    recording's before the slices'."""

    def __init__(self, sent=0, per_s=OBSERVES_PER_S):
        self.most = max(2, int(per_s) - 1)
        self.kept = max(1, int(self.most * LOOKS_SHARE))
        self.cond = threading.Condition()
        # When each observation in the last OBSERVE_S left, and whether it
        # was a look.
        self.sent = [(time.monotonic(), False)] * sent
        # The reads waiting, by kind.
        self.waiting = {"record": 0, "slice": 0}

    def room(self, now):
        while self.sent and now - self.sent[0][0] >= OBSERVE_S:
            self.sent.pop(0)
        return self.most - len(self.sent)

    def look(self):
        """Whether a look may leave now; counted if it may."""
        with self.cond:
            now = time.monotonic()
            room = self.room(now)
            if room <= 0:
                return False
            if any(self.waiting.values()) and sum(1 for _, look in self.sent if look) >= self.kept:
                return False
            self.sent.append((now, True))
            return True

    def read(self, kind):
        """Wait until a read of `kind` may leave; counted when it does."""
        with self.cond:
            self.waiting[kind] += 1
            try:
                while True:
                    now = time.monotonic()
                    room = self.room(now)
                    looks = sum(1 for _, look in self.sent if look)
                    # The looks' share is kept for them.
                    room = min(room, self.most - self.kept - (len(self.sent) - looks))
                    if room > 0 and (kind == "record" or not self.waiting["record"]):
                        self.sent.append((now, False))
                        return
                    wait = OBSERVE_S - (now - self.sent[0][0]) if self.sent else POLL_S
                    self.cond.wait(max(0.005, min(wait, POLL_S)))
            finally:
                self.waiting[kind] -= 1


def limited(e):
    """Whether sim86 refused an observation as one too many."""
    return "limited to" in str(e)


class Looks:
    """The looks at a run's nets: one leaves every POLL_S, up to LOOKS out
    at once, and they are taken in the order they left, each with the time
    it came back."""

    def __init__(self, run, gate=None, lane=None, few=False):
        self.run = run
        self.gate = gate
        self.lane = lane
        # Every net looked at is a lane net: its traces are not needed.
        self.few = few
        self.out = []
        self.lock = threading.Lock()
        self.back = threading.Event()
        self.left = time.monotonic()
        # When the gate last left a look out.
        self.held = 0.0

    def send(self):
        """Another look, if fewer than LOOKS are out; reaching back over
        the time since the one before."""
        with self.lock:
            now = time.monotonic()
            if len(self.out) >= LOOKS or now - self.left < POLL_S - 0.002:
                return
            if self.gate is not None and not self.gate.look():
                self.held = now
                return
            reach = int((now - self.left) * 1.5e9) + OVERLAP_NS + 500_000_000
            self.left = now
            look = {"done": False}
            self.out.append(look)
        lane = self.lane
        specs = lane.specs(now) if lane is not None and lane.on is not False else None

        def go():
            try:
                if specs:
                    try:
                        if self.few and lane.on:
                            snapshot = self.run._observe(min(MAX_WINDOW_NS, reach), pixels=LANE_PIXELS, measure=specs)
                        else:
                            snapshot = self.run._observe(min(MAX_WINDOW_NS, reach), measure=specs)
                    except TypeError:
                        # A package with no measure: the lane is off.
                        lane.on = False
                        snapshot = self.run._observe(min(MAX_WINDOW_NS, reach))
                    except Exception as e:  # noqa: BLE001 - a measure refused turns the lane off
                        if limited(e) or lane.on:
                            raise
                        lane.on = False
                        snapshot = self.run._observe(min(MAX_WINDOW_NS, reach))
                    snapshot["_specs"] = specs
                else:
                    snapshot = self.run._observe(min(MAX_WINDOW_NS, reach))
                look["snapshot"] = snapshot
            except Exception as e:  # noqa: BLE001 - raised where it is taken
                if not limited(e):
                    look["error"] = e
            look["at"] = time.monotonic()
            with self.lock:
                look["done"] = True
            self.back.set()

        threading.Thread(target=go, daemon=True).start()

    def wait(self, stop):
        """Until a look is back or the next is due; whether `stop` is set."""
        with self.lock:
            full = len(self.out) >= LOOKS
        due = POLL_S if full else self.left + POLL_S - time.monotonic()
        # A look the gate left out is tried again a little later.
        due = max(due, self.held + POLL_S / 2 - time.monotonic())
        if due > 0:
            self.back.wait(due)
        self.back.clear()
        return stop.is_set()

    def taken(self):
        """The looks back, in the order they left: (snapshot, when)."""
        with self.lock:
            done = []
            while self.out and self.out[0]["done"]:
                done.append(self.out.pop(0))
        for look in done:
            if "error" in look:
                raise look["error"]
            if "snapshot" not in look:
                # Refused as one too many: the next look reaches back.
                continue
            yield look["snapshot"], look["at"]


class Lane:
    """The shown nets measured a bucket of BUCKET_NS at a time, beside the
    looks: each look asks sim86 for the buckets from where each net is
    said to on past the board's time, and every bucket that comes back
    whole is said as "bucket" (its changes, its rising edges, its duty,
    the level it ends at, and its changes one by one while sim86 lists
    them all), in order. ter shows a lane net from its buckets only, so its time line
    never passes a bucket it has not had: what it draws is never drawn
    again. Each bucket lists every change, so it is the net's record too:
    one read of the net feeds all ter shows of it, and nothing is read in
    slices. A package or sim86 that does not measure turns it off, and the
    nets are said by their pins alone, as before."""

    def __init__(self, nets):
        self.nets = list(nets)
        self.lock = threading.Lock()
        # None until the first look says whether sim86 measures.
        self.on = None
        self.to_ns = {net: 0 for net in self.nets}
        self.board_ns = 0
        self.board_at = time.monotonic()

    def restart(self):
        """A new run from 0: the same nets, measured the same way."""
        with self.lock:
            self.to_ns = {net: 0 for net in self.nets}
            self.board_ns = 0
            self.board_at = time.monotonic()

    def saw(self, board_ns, at):
        with self.lock:
            if board_ns >= self.board_ns:
                self.board_ns, self.board_at = board_ns, at

    def specs(self, now):
        """The buckets a look asks for: each net's from where it is said
        to a little past where the board should be by the time the look
        is answered, at most MEASURES_A_LOOK in all. Every net has one
        first, the furthest behind first; the rest go to the nets furthest
        behind, so no net falls behind the others for the sake of one."""
        with self.lock:
            est = self.board_ns + int(max(0.0, now - self.board_at) * 1.5e9) + 2 * BUCKET_NS
            want = {}
            for net in self.nets:
                a = self.to_ns[net]
                want[net] = max(1, min(BUCKETS_A_LOOK, -(-(est - a) // BUCKET_NS)))
            asked = {net: 0 for net in self.nets}
            left = MEASURES_A_LOOK
            while left > 0:
                # The net whose asked buckets end the earliest, of those
                # that want more.
                behind = [net for net in self.nets if asked[net] < want[net]]
                if not behind:
                    break
                net = min(behind, key=lambda n: (asked[n] > 0, self.to_ns[n] + asked[n] * BUCKET_NS))
                asked[net] += 1
                left -= 1
            out = []
            for net in self.nets:
                a = self.to_ns[net]
                for _ in range(asked[net]):
                    out.append({"wire": net, "fromNs": a, "toNs": a + BUCKET_NS, "list": BUCKET_LIST})
                    a += BUCKET_NS
            return out

    def took(self, snapshot):
        """What a look back measured, said bucket by bucket. The first
        look says whether sim86 measures at all."""
        specs = snapshot.get("_specs")
        measured = snapshot.get("measured")
        if not specs:
            return
        with self.lock:
            if self.on is None:
                self.on = isinstance(measured, list)
                if self.on:
                    say({"ev": "lane", "nets": self.nets})
            if not self.on or not isinstance(measured, list):
                return
            for spec, got in zip(specs, measured):
                net = spec["wire"]
                if not isinstance(got, dict) or got.get("wire", net) != net:
                    continue
                if spec["fromNs"] != self.to_ns.get(net):
                    continue
                bucket = whole_bucket(spec, got)
                if bucket is None:
                    continue
                say(bucket)
                self.to_ns[net] = spec["toNs"]


def whole_bucket(spec, got):
    """A bucket sim86 measured, as it is said; None when it is not whole
    yet (the board is not past its end)."""
    try:
        if got.get("partial") or int(got.get("fromNs")) != spec["fromNs"] or int(got.get("toNs")) != spec["toNs"]:
            return None
        if int(got.get("measuredToNs", spec["toNs"])) < spec["toNs"]:
            return None
        level = 1 if got.get("level") == "high" else 0
        edges = int(got.get("edges") or 0)
        rises = int(got.get("rising") or 0)
        falls = int(got.get("falling") or 0)
    except (TypeError, ValueError):
        return None
    duty = got.get("duty")
    duty = float(level) if duty is None else max(0.0, min(1.0, float(duty)))
    # The level it starts at: one rise more than falls ends it high.
    start = level if rises == falls else (0 if rises > falls else 1)
    bucket = {"ev": "bucket", "net": spec["wire"], "from_ns": spec["fromNs"], "to_ns": spec["toNs"],
              "edges": edges, "rises": rises, "duty": duty, "start": start, "level": level}
    # Its rate from its periods: rises counted in 100 ms are steps of 10 Hz.
    hz = got.get("frequencyHz")
    if isinstance(hz, (int, float)) and not isinstance(hz, bool) and 0 < hz < 1e9:
        bucket["hz"] = round(float(hz), 3)
    listed = got.get("listed")
    # A bucket with no edges has no list from sim86, and no changes.
    if listed is None and edges == 0 and got.get("moreFromNs") is None:
        listed = []
    # Its changes only when sim86 listed every one: a bucket with more
    # than BUCKET_LIST says none, and ter knows the record has a hole.
    if isinstance(listed, list) and got.get("moreFromNs") is None and len(listed) >= edges:
        changes, now = [], start
        for item in listed:
            try:
                t = int(item.get("timeNs"))
            except (TypeError, ValueError, AttributeError):
                continue
            new = 1 if item.get("level") == "high" else 0
            if spec["fromNs"] <= t < spec["toNs"] and new != now:
                changes.append([t, new])
                now = new
        if len(changes) <= edges and now == level:
            bucket["changes"] = changes
    return bucket


class Said:
    """The time line said last, and the pins said against it: a pin at or
    before it was read on in slices after the time went past it, and says
    it is late."""

    def __init__(self):
        self.t_ns = 0
        self.lock = threading.Lock()

    def time(self, t_ns, behind):
        """The board is at `t_ns`; `behind` is how far each shown net still
        being read is heard, so ter holds those nets there."""
        with self.lock:
            if t_ns <= self.t_ns:
                return
            self.t_ns = t_ns
            event = {"ev": "time", "t_ns": t_ns}
            if behind:
                event["behind"] = behind
            say(event)

    def pin(self, event):
        with self.lock:
            if event["t_ns"] <= self.t_ns:
                event["late"] = True
            say(event)


class Tail:
    """One net of a running board: each look says what changed since the
    last one. A stretch too busy to come back edge by edge in a look is
    read on in slices (Catcher), so every change is said, in time order.
    A quiet tail says nothing: it keeps the levels for the net's volts to
    carry. The looks and the slices change it under its lock."""

    def __init__(self, pin, quiet=False, run=None, times=None, gate=None):
        self.pin = pin
        self.run = run
        self.gate = gate
        self.times = times or Said()
        self.lock = threading.Lock()
        # Its run is over or reset: nothing more is said.
        self.gone = False
        # Said up to here.
        self.to_ns = 0
        # How far the looks say the net is recorded: what is past to_ns
        # is read in slices.
        self.want = 0
        # The net's changes a ns in the last slice read; None before one.
        self.rate = None
        # Its last slice was too busy to say edge by edge.
        self.dense = False
        # How far a slice reaches while the rate is not known.
        self.probe = FIRST_SLICE_NS
        self.last_ns = -1
        self.level = None
        self.begun = False
        self.quiet = quiet
        # A quiet tail's levels, [(t_ns, level)], oldest first.
        self.changes = []
        # Its net is shown and recorded from its buckets (Lane): it reads
        # and says nothing itself.
        self.lane = False

    def said(self, t, level):
        if self.quiet:
            self.changes.append((t, level))
        elif not self.gone:
            self.times.pin({"ev": "pin", "t_ns": t, "net": self.pin, "level": level})

    def close(self):
        """Nothing more is said, once a slice being read is in."""
        with self.lock:
            self.gone = True

    def skipped(self, a, b, last=False):
        """Nothing from `a` to `b` is read or said: ter is told so."""
        if b > a and not self.quiet and (last or not self.gone):
            say({"ev": "gap", "net": self.pin, "from_ns": a, "to_ns": b})

    def left(self):
        """The run is over: what the slices did not reach is a gap."""
        with self.lock:
            if not self.lane:
                self.skipped(self.to_ns, self.want, last=True)

    def level_at(self, t):
        """The level the net had at `t`, as far as the looks said; None
        when they did not."""
        found = None
        for when, level in self.changes:
            if when > t:
                break
            found = level
        return found

    def forget(self, before):
        """Drop the levels no time from `before` on needs."""
        keep = 0
        for i, (when, _) in enumerate(self.changes):
            if when <= before:
                keep = i
        del self.changes[:keep]

    def take(self, trace):
        with self.lock:
            self.took(trace)

    def took(self, trace):
        if self.lane:
            return
        to_ns = int(trace.get("toNs") or 0)
        need = max(0, self.to_ns - OVERLAP_NS)
        exact = (
            trace.get("mode") == "exact"
            and not trace.get("buckets")
            and int(trace.get("fromNs") or 0) <= need
            and int(trace.get("exactFromNs") or 0) <= need
            and int(trace.get("availableFromNs") or 0) <= need
        )
        self.want = max(self.want, to_ns)
        if not exact:
            # Read in slices from to_ns on.
            return
        if not self.begun:
            self.begun = True
            self.level = level_of(trace.get("initialState"))
            if self.level is not None:
                self.said(0, self.level)
        for edge in trace.get("edges") or []:
            t = int(edge.get("timeNs", -1))
            new = level_of(edge.get("state"))
            if new is None or t <= self.last_ns or t > to_ns:
                continue
            self.last_ns = t
            if new != self.level:
                self.level = new
                self.said(t, new)
        self.to_ns = max(self.to_ns, to_ns)

    def behind(self):
        return not self.lane and self.to_ns < self.want

    def slice(self):
        """Read on from to_ns towards what the looks reached, one slice.
        The read is outside the lock: the looks go on meanwhile, and what
        they said is not said again."""
        with self.lock:
            if self.gone or not self.behind():
                return
            if self.want - self.to_ns > BEHIND_NS:
                # Too far behind to catch up: on from close to the looks,
                # the level there read with the next slice.
                self.skipped(self.to_ns, self.want - CATCH_UP_NS)
                self.to_ns = self.last_ns = self.want - CATCH_UP_NS
                self.level = None
            a = self.to_ns
            span = CATCH_UP_NS
            if self.rate and not self.dense:
                span = min(span, max(MIN_SLICE_NS, int(EDGES_PER_SLICE / self.rate)))
            elif not self.rate and not self.dense:
                span = min(span, self.probe)
            b = min(self.want, a + span)
        reader = Reader(self.run, self.pin, b, CATCH_UP_READS, self.gate, "slice")
        try:
            reader.read(a, b)
            if reader.ran_out is not None and reader.ran_out > a:
                # Busier than its rate said: what was read is said, the
                # next slice reads on from there.
                b = reader.ran_out
                reader.pieces = [p for p in reader.pieces if p[1] < b]
            got = reader.joined()
        except Exception:  # noqa: BLE001 - a slice not read is skipped
            got = None
        with self.lock:
            if self.gone:
                return
            if got is None:
                if self.to_ns == a:
                    self.level = None
                self.skipped(self.to_ns, b)
                self.to_ns = max(self.to_ns, b)
                return
            changes = len(got.get("edges") or []) + sum(c or 0 for _, _, c in got.get("lost") or [])
            self.rate = changes / (b - a) if changes else None
            if not changes:
                self.probe = min(CATCH_UP_NS, self.probe * FIRST_SLICE_GROWS)
            # A slice denser than the recording reads edge by edge is not
            # said either, as it would flood ter: lost to the live view,
            # its level read again after it, and the next slice wide.
            self.dense = changes >= DENSE_MIN and changes * 1_000_000 > DENSE_PER_MS * (b - a)
            if self.dense:
                self.level = None
                self.skipped(self.to_ns, b)
                self.last_ns = max(self.last_ns, b)
                self.to_ns = max(self.to_ns, b)
                return
            # The level at a is news only while nothing past a was said.
            level = got.get("initial") if self.to_ns == a else None
            if not self.begun and level is not None:
                self.begun = True
                self.said(a, level)
                self.level = level
            elif level is not None and self.level is None:
                self.level = level
                self.said(a, level)
            for t, new in got.get("edges") or []:
                if t <= self.last_ns:
                    continue
                self.last_ns = t
                if new != self.level:
                    self.level = new
                    self.said(t, new)
            self.to_ns = max(self.to_ns, b)


class Catcher(threading.Thread):
    """Reads the nets too busy for a look on, a slice at a time, most
    behind first, beside the looks: a net being caught up never holds a
    look back, and a shown one never holds the time."""

    def __init__(self, tails):
        super().__init__(daemon=True)
        self.tails = tails
        self.done = threading.Event()
        self.kick = threading.Event()

    def run(self):
        while not self.done.is_set():
            behind = sorted((t for t in self.tails.values() if t.behind()), key=lambda t: t.to_ns)
            if not behind:
                self.kick.wait(POLL_S)
                self.kick.clear()
                continue
            for tail in behind:
                if self.done.is_set():
                    break
                tail.slice()

    def drain(self, limit_s):
        """Until every net is said up to where the looks reached, or for
        `limit_s` at most."""
        until = time.monotonic() + limit_s
        self.kick.set()
        while time.monotonic() < until and any(t.behind() for t in self.tails.values()):
            time.sleep(0.02)

    def close(self):
        """Its tails say nothing more, once a slice being read is in."""
        self.done.set()
        self.kick.set()
        for tail in self.tails.values():
            tail.close()


class Recorder(threading.Thread):
    """Reads the watched nets' recording beside the looks, as the board
    makes it, while sim86 still holds every piece, and a little behind the
    board; says what it read so far, so ter can end the run once its
    checks are decided, and the whole of it once it is in."""

    def __init__(self, run, watch, end_ns, mine, shows, gate=None):
        super().__init__(daemon=True)
        self.sim = run
        self.watch = watch
        self.end_ns = end_ns
        self.mine = mine
        self.shows = shows
        self.readers = {pin: Reader(run, pin, end_ns, gate=gate) for pin in watch}
        self.cond = threading.Condition()
        self.ready = 0
        self.done = False
        # What stopped it, raised where the looks are.
        self.error = None

    def needs(self):
        """Where the reads still have to go on from, while the check's
        window is not all read; None once it is, or with no net watched."""
        if self.done or not self.readers:
            return None
        read_to = min(reader.read_to for reader in self.readers.values())
        return read_to if read_to < self.end_ns else None

    def offer(self, ready):
        """The board is recorded up to `ready`."""
        with self.cond:
            if ready > self.ready:
                self.ready = ready
                self.cond.notify()

    def run(self):
        read_to = 0
        read_at = time.monotonic()
        while True:
            with self.cond:
                while not self.done:
                    ready = min(self.end_ns, self.ready)
                    wall = time.monotonic()
                    if ready > read_to and (
                        ready >= self.end_ns or ready - read_to >= READ_AHEAD_NS or wall - read_at >= PART_EVERY_S
                    ):
                        break
                    self.cond.wait(POLL_S)
                if self.done:
                    return
            try:
                for reader in self.readers.values():
                    reader.upto(ready)
                pins = {pin: reader.joined() for pin, reader in self.readers.items()}
                if ready < self.end_ns:
                    # So ter can judge what is in, and end the run once
                    # its checks are decided.
                    said = recording(self.sim, self.watch, ready, pins, "part", self.mine, self.shows)
                else:
                    said = recording(self.sim, self.watch, self.end_ns, pins, mine=self.mine, shows=self.shows)
            except Exception as e:  # noqa: BLE001 - raised where the looks are
                self.error = e
                return
            with self.cond:
                if self.done:
                    return
                say(said)
            read_to = ready
            read_at = time.monotonic()
            if read_to >= self.end_ns:
                return

    def close(self):
        """Nothing more is said, once a read under way is in."""
        with self.cond:
            self.done = True
            self.cond.notify()


class Volts:
    """An analog net's voltage while the board runs: each look's exact
    samples, said as a "pin" event with "volts" when they change, at most
    once per VOLTS_EVERY_NS of simulated time. A change inside that time
    waits for its end, and only the newest such change is said."""

    def __init__(self, tail):
        self.tail = tail
        self.seen_ns = -1
        self.seen = None
        self.said_ns = None
        self.said = None
        self.pending = None
        self.receiver = {}

    def take(self, analog):
        if analog.get("mode") != "exact" or analog.get("buckets"):
            return
        if isinstance(analog.get("receiver"), dict):
            self.receiver = analog["receiver"]
        steps = {}
        for point in analog.get("points") or []:
            try:
                t, v = int(point[0]), round(float(point[1]), VOLTS_DECIMALS)
            except (TypeError, ValueError, IndexError):
                continue
            if t >= self.seen_ns:
                # The newest value at a time is the one that holds.
                steps.pop(t, None)
                steps[t] = v
        for t in sorted(steps):
            v = steps[t]
            if v != self.seen:
                self.change(t, v)
            self.seen_ns, self.seen = t, v
        to_ns = int(analog.get("toNs") or 0)
        self.flush(to_ns)
        self.tail.forget(self.pending[0] if self.pending is not None else min(self.seen_ns, to_ns))

    def slot(self):
        t, _ = self.pending
        return t if self.said_ns is None else max(t, self.said_ns + VOLTS_EVERY_NS)

    def change(self, t, v):
        if self.pending is not None and self.slot() <= t:
            self.say(self.slot(), self.pending[1])
            self.pending = None
        if self.said_ns is None or t >= self.said_ns + VOLTS_EVERY_NS:
            self.pending = None
            self.say(t, v)
        else:
            self.pending = (t, v)

    def flush(self, to_ns):
        if self.pending is not None and self.slot() <= to_ns:
            self.say(self.slot(), self.pending[1])
            self.pending = None

    def level(self, t, v):
        level = self.tail.level_at(t)
        if level is not None:
            return level
        try:
            if v >= float(self.receiver["vih"]):
                return 1
            if v <= float(self.receiver["vil"]):
                return 0
        except (KeyError, TypeError, ValueError):
            pass
        return self.said[1] if self.said is not None else 0

    def say(self, t, v):
        level = self.level(t, v)
        if (v, level) == self.said:
            return
        say({"ev": "pin", "t_ns": t, "net": self.tail.pin, "level": level, "volts": v})
        self.said = (v, level)
        self.said_ns = t


def recording(run, watch, end_ns, pins, ev="recording", mine=(), shows=None):
    """The recording from 0 to end_ns: the whole of it, or ("part") as
    far as it is read yet. The plans `mine`, {(run id, plan)}, are the
    page's presses, not the check's, and are left out. `shows`: what the
    request's "display_parts" showed."""
    return {
        "displays": shows.upto(end_ns) if shows is not None else {},
        "ev": ev,
        "run": run.id,
        "started_ns": 0,
        "paused_at_start": True,
        "end_ns": end_ns,
        "pins": pins,
        "serial": [
            [float(line.t), str(line.source), str(line.line)]
            for line in run.serial.lines
            if float(line.t) * 1e6 <= end_ns
        ],
        "applied": [applied(frame) for frame in run.plan_events if (run.id, frame.get("plan")) not in mine],
    }


def signals(request, client):
    """The programmed part's pins and the chip signal each is, from
    sim86's catalog: {"D12": "PA6"}. Only names what a live run shows, so
    a catalog that does not answer leaves it empty."""
    try:
        with open(request["board"], encoding="utf-8") as f:
            board = json.load(f)
        mcu = next(iter(request.get("firmware") or {}))
        parts = board.get("parts") or board.get("components") or []
        kind = next(p["type"] for p in parts if p.get("id") == mcu)
        pins = catalog(client, kind).get("pins") or []
        return {str(p["name"]): str(p["signal"]) for p in pins if p.get("name") and p.get("signal")}
    except Exception:  # noqa: BLE001 - names are a nicety, never a failure
        return {}


def hold(run, recorder, now_ns, held):
    """Hold the board while the recording's reads are too far behind it,
    and let it run on once they are close again; whether it is held."""
    needs = recorder.needs()
    if not held and needs is not None and now_ns - needs > HOLD_NS:
        run.pause()
        return True
    if held and (needs is None or now_ns - needs < HOLD_UNTIL_NS):
        run.resume()
        return False
    return held


def live(request):
    from sim86 import Run

    end_ns = int(request["timeout_ms"]) * 1_000_000
    watch = list(request.get("watch") or [])
    # Observed beside the watched nets, never read into the recording: a
    # net shown only cannot fail or hold back the check's window.
    shown = [net for net in request.get("show") or [] if net not in watch]
    # ter can say stop while the run is still being made.
    told = Told()
    told.start()
    board, client, starts, inputs = opened(request)
    told.inputs = inputs
    # A board file may carry limits of its own, meant for sim86's command.
    # ter holds a live run's limit: no simulated-time limit at all.
    board.limits = {}
    names = signals(request, client) if watch or shown else {}
    controls = part_controls(board, client, starts)
    try:
        mcu = next(iter(request.get("firmware") or {}))
        lit = onboard(catalog(client, next(p.type for p in board.parts if p.id == mcu)))
    except Exception:  # noqa: BLE001 - the board's own LEDs are a nicety
        lit = []
    shows = Shows(
        request.get("data_parts") or [], request.get("display_parts") or [], fields=request.get("state_fields")
    )
    try:
        analog = analog_nets(board, client, watch + shown)
    except Exception:  # noqa: BLE001 - volts are a nicety
        analog = set()
    if told.stop.is_set():
        raise Failed("stopped", "ter stopped the run before it started")

    def begin(shown):
        """A new run of the board, paused at 0 with its nets observed, and
        the shown nets sim86 took."""
        with warnings.catch_warnings():
            warnings.simplefilter("ignore")
            new = Run.start(
                board, client,
                duration=None,
                realtime=float(request["realtime_ms"]),
                scenario=request.get("scenario") or None,
                paused=True,
            )
        told.attach(new)
        # sim86 says there when it does a press's plan, and what a part
        # shows.
        def heard(frame):
            told.worker.heard(new, frame)
            shows.heard(new, frame)

        new._frame_listener = heard
        try:
            halt = new.status()
            if not halt.paused or halt.time_ns != 0:
                raise Failed("not_paused", f"the recording starts {halt.time_ns / 1e6:.3f} ms in")
            start_inputs(new, starts, inputs)
            start_typing(new, request)
            if watch:
                observe(new, watch)
            if shown:
                try:
                    observe(new, shown)
                except Exception:  # noqa: BLE001 - shown nets are a nicety
                    shown = []
        except BaseException:
            try:
                new.stop()
            except Exception:
                pass
            raise
        return new, shown

    run, shown = begin(shown)
    lines = Lines()
    try:
        observed = watch + shown
        say({"ev": "started", "run": run.id, "signals": names, "controls": controls,
             "onboard": lit, "analog": sorted(analog)})
        lines.follow(run)
        shows.follow(run)
        run.resume()

        def fresh():
            said = Said()
            # The run's observations so far: one for each list observed.
            import sim86

            gate = Gate(sum(1 for pins in (watch, shown) if pins), getattr(sim86, "OBSERVES_PER_S", OBSERVES_PER_S))
            tails = {pin: Tail(pin, quiet=pin in analog, run=run, times=said, gate=gate) for pin in observed}
            for pin in lane.nets:
                tails[pin].lane = bool(lane.on)
            volts = {pin: Volts(tails[pin]) for pin in observed if pin in analog}
            catcher = Catcher(tails)
            catcher.start()
            # With no net watched too: its parts carry what the parts
            # showed and the serial lines, which checks judge.
            recorder = Recorder(run, watch, end_ns, told.worker.mine, shows, gate)
            recorder.start()
            return said, tails, volts, catcher, recorder, gate

        # Every net the page shows, watched or not, that is not analog is
        # measured in buckets: a run that is checked streams its nets as one
        # that is not, and the recording is read beside them (Recorder).
        lane = Lane([pin for pin in observed if pin not in analog])
        said, tails, volts, catcher, recorder, gate = fresh()
        few = set(lane.nets) == set(observed)
        looks = Looks(run, gate, lane if lane.nets else None, few)
        now_ns = 0
        held = False
        looked = time.monotonic()
        while True:
            # A look every POLL_S, whatever the last one took.
            if observed:
                if looks.wait(told.stop):
                    break
            elif told.stop.wait(max(0.0, POLL_S - (time.monotonic() - looked))):
                break
            reset = told.take_reset()
            if reset is not None:
                catcher.close()
                recorder.close()
                told.detach()
                try:
                    run.stop()
                except Exception:
                    pass
                # The old run's last lines come before the reset is said.
                lines.leave()
                shows.leave()
                try:
                    run, shown = begin(shown)
                except Exception as e:  # noqa: BLE001 - said, then the end of the run
                    say({"ev": "refused", "id": reset, "message": str(e) or type(e).__name__})
                    if told.stop.is_set():
                        break
                    raise
                if told.stop.is_set():
                    break
                observed = watch + shown
                say({"ev": "reset", "id": reset, "run": run.id})
                lane.nets = [pin for pin in lane.nets if pin in observed]
                lane.restart()
                if lane.on and lane.nets:
                    say({"ev": "lane", "nets": lane.nets})
                lines.follow(run)
                shows.follow(run)
                run.resume()
                said, tails, volts, catcher, recorder, gate = fresh()
                # The old run's looks still out are left to it.
                few = set(lane.nets) == set(observed)
                looks = Looks(run, gate, lane if lane.nets else None, few)
                now_ns = 0
                held = False
                looked = time.monotonic()
                continue
            try:
                if run.ended is None:
                    wall = time.monotonic()
                    board_ns = None
                    if observed:
                        looks.send()
                        for snapshot, back in looks.taken():
                            if isinstance(snapshot.get("simulationTimeNs"), int):
                                board_ns = snapshot["simulationTimeNs"]
                                told.saw(run, board_ns, back)
                                lane.saw(board_ns, back)
                            # The buckets first: once sim86 measures, a lane
                            # net is said by them alone.
                            lane.took(snapshot)
                            if lane.on:
                                for pin in lane.nets:
                                    tails[pin].lane = True
                            wires = snapshot.get("wires", [])
                            for wire in wires:
                                tail = tails.get(wire.get("id"))
                                trace = wire.get("wireTrace")
                                if tail is not None and isinstance(trace, dict) and "mode" in trace:
                                    tail.take(trace)
                            # After every level of the look is in.
                            for wire in wires:
                                net = volts.get(wire.get("id"))
                                if net is not None and isinstance(wire.get("analog"), dict):
                                    net.take(wire["analog"])
                        # The nets too busy for a look are read on beside it.
                        if any(tail.behind() for tail in tails.values()):
                            catcher.kick.set()
                    # How far the board is: the watched nets' looks, so a
                    # shown net that never comes back holds nothing up; a
                    # lane net is as far as the board.
                    edged = [pin for pin in watch if not tails[pin].lane]
                    if edged:
                        now_ns = min(tails[pin].to_ns for pin in edged)
                    elif observed:
                        # Where the last look back said; none back yet keeps it.
                        if board_ns is not None:
                            now_ns = board_ns
                    else:
                        now_ns = run.status().time_ns
                    # A shown net still being read holds nothing up: ter is
                    # told how far it is heard, and its changes said after
                    # this time are late.
                    looked = wall
                    said.time(now_ns, {pin: t.to_ns for pin, t in tails.items()
                                       if pin not in watch and not t.quiet and not t.lane
                                       and t.to_ns < now_ns})
                lines.heard(run)
                if run.ended is None:
                    recorder.offer(now_ns - TAIL_NS)
                    held = hold(run, recorder, now_ns, held)
                if recorder.error is not None:
                    raise recorder.error
            except Exception:
                # A run that ended, or was stopped, under a request is an
                # ended run.
                if run.ended is None and not told.stop.is_set():
                    raise
            if run.ended is not None:
                break
        if not told.stop.is_set():
            # A run over on its own: the nets still being read are said to
            # its end first.
            catcher.drain(DRAIN_S)
        catcher.close()
        for tail in tails.values():
            tail.left()
        recorder.close()
        ended = run.ended
        if told.stop.is_set():
            reason = "stopped"
        elif ended in (None, "disconnected"):
            reason = "disconnected"
        else:
            reason = str(ended)
        lines.leave()
        shows.leave()
        say({"ev": "ended", "reason": reason})
        return {"run": run.id}
    finally:
        # Nothing of the run is said after its end, or after the answer.
        try:
            catcher.close()
            recorder.close()
        except NameError:
            pass
        lines.leave()
        shows.leave()
        try:
            run.stop()
        except Exception:
            pass


def applied(frame):
    """One scenario event the simulator reported, as it reported it."""
    keep = {}
    for key in ("atNs", "timeNs", "simulationTimeNs", "part", "component", "action", "input", "value", "event",
                "kind", "status", "ok", "error", "message"):
        if key in frame:
            keep[key] = frame[key]
    return keep


def balance():
    from sim86 import Client

    data = Client().gql("{ getSubscriptionDetails { creditBalanceCents plan isActive } }")
    details = data.get("getSubscriptionDetails") or {}
    credits = details.get("creditBalanceCents")
    if not isinstance(credits, (int, float)):
        raise Failed("api", "sim86 did not say how many credits the account has")
    return {"balance": {"credits": int(credits), "plan": str(details.get("plan") or "")}}


def view(run_id):
    """The address of sim86's own page for a run, signed in the way the
    package's `open_live` does it: the key rides in the #fragment, which a
    browser never sends to a server."""
    import urllib.parse

    from sim86 import Client

    client = Client()
    key = client.api_key
    if not key:
        raise Failed("no_key", "sim86 has no key on this machine")
    return {"view": f"{client.live_url(run_id)}#{urllib.parse.urlencode({'key': key})}"}


def has_key():
    """Whether the package finds a key (the environment, a token.env, or
    the one `sim86 login` stored). The key itself stays with the package."""
    from sim86 import Client

    return bool(Client().api_key)


def main(argv):
    out = {"helper": HELPER, "ok": False, "python": ".".join(str(n) for n in sys.version_info[:3])}
    try:
        try:
            import sim86
        except ImportError as e:
            raise Failed("missing", f"the sim86 package is not in this Python: {e}")
        out["sim86"] = str(getattr(sim86, "__version__", ""))
        mode = argv[1] if len(argv) > 1 else ""
        if mode == "run" and len(argv) > 2:
            with open(argv[2], encoding="utf-8") as f:
                out.update(record(json.load(f)))
        elif mode == "live" and len(argv) > 2:
            with open(argv[2], encoding="utf-8") as f:
                out.update(live(json.load(f)))
        elif mode == "balance":
            out.update(balance())
        elif mode == "view" and len(argv) > 2:
            out.update(view(argv[2]))
        elif mode == "version":
            out["key"] = has_key()
        else:
            raise Failed("internal", "usage: ter_sim86.py run <request.json> | live <request.json> | balance | view <run> | version")
        out["ok"] = True
    except Failed as e:
        out["error"] = {"kind": e.kind, "message": e.message}
    except Exception as e:  # noqa: BLE001 - every failure becomes one JSON object
        kind = "internal"
        try:
            from sim86 import Sim86Error

            if isinstance(e, Sim86Error):
                kind = classify(e)
        except ImportError:
            pass
        out["error"] = {"kind": kind, "message": f"{e}" or type(e).__name__}
    say(out)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
