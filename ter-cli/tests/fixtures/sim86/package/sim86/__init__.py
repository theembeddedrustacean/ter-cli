"""A stand-in for the sim86 package, for ter's tests: ter's helper runs
against it as it runs against sim86's own, with no network.

Every board is a heartbeat on mcu.D1, two 100 ms flashes a second from
143 ms in, with a boot banner and a line a second on its serial port. As
sim86 does, it answers for windows of at most 10 s, holds the last 10 s
of a net only, and keeps a paused board at its time.

It keeps what it is asked in the folder $FAKE_SIM86_DIR, where files
change what it does:

    speed         how fast a running board goes against the wall clock (1)
    hang-observe  a look at a running board never answers
    slow-look     how many ms a look at a running board takes to answer,
                  each on its own, as sim86 answers two at once
    slow-read     how many ms a read back of a running board's recording
                  (a window that ends at a time asked) takes to answer, as
                  over a slow link
    slow-start    how many seconds a run takes to be made
    catalog       the pins of every part type, as the catalog gives them
    parts         catalog entries by part type, {"Ldr": {...}}
    analog        an analog net's volts as steps, {"mcu.A0": [[t_ns, volts], ...]};
                  its level follows them (high from 2.31 V, low to 0.99 V),
                  and every other net reads 0 V
    flood         [from_ns, to_ns]: mcu.D1 changes every 4 us in that
                  stretch, as a pin toggled in a loop with no delay does,
                  or every third number of ns when there is one
                  ([from_ns, to_ns, every_ns]); a window of more than 1000
                  changes comes back as a summary of buckets, as sim86's
                  does
    lag           how many ms after the board's time as it is sent an event
                  sent to a running board takes hold, as sim86 runs ahead
                  of the time it says (0); one sent to a paused board takes
                  hold at the time it is paused at
    slow-pause    how many seconds a pause takes to answer, as a busy
                  board's does
    no-hold       a pause answers but the board runs on, so reads that
                  fall more than 10 s behind it find their stretch gone
    no-schedule   a plan (`schedule`) is refused
    no-push       on_line takes a callback and never calls it
    late-line     a run stopped prints one more line ("late") this many
                  seconds after, from a thread the process waits for

As sim86 takes at most 10 observations a second of a run, it says it
takes OBSERVES_PER_S: 10, or 10 for each step of a `speed` over 1, so a
board run faster is read as a real one at its own speed is.

and where it writes `runs` (a line per run made), `stopped` (a line per
run stopped through the account, as `stop_run` does), `events` (a line
per event sent to a part, with the board's time it takes hold at) and
`configs` (each run's parts' configs, as they would be sent), `looks`
(the wall clock, in ms, of each look asked of a running board) and
`pauses` (the board's time at each pause).

A plan of one step for a part (sim86's `schedule` request with an `env`)
is done at its time, or `lag` ms past the board's time as it is sent when
that is later, as sim86 does one sent too close; once the board is there
its event is written to `events` with that time, and the run's frame
listener is sent the `acted` fault_event sim86 sends.

As sim86's package does, a run calls its `on_line` callbacks from a
thread of its own, a line at a time, as the board prints them.
"""
import json
import os
import threading
import time

__version__ = "0.2.0"

LOW, HIGH = 1, 2
KEEPS_NS = 10_000_000_000
# Where in each second the LED changes, and to what.
BEAT = [(143_000_000, 1), (243_000_000, 0), (343_000_000, 1), (443_000_000, 0)]

_runs = {}
_lock = threading.Lock()


class Sim86Error(Exception):
    pass


class AuthError(Sim86Error):
    pass


class ApiError(Sim86Error):
    def __init__(self, message, status=None):
        super().__init__(message)
        self.status = status


class CircuitRefused(ApiError):
    pass


class OutOfCredits(ApiError):
    pass


class RunEnded(Sim86Error):
    pass


def __getattr__(name):
    if name == "OBSERVES_PER_S":
        return int(10 * max(1.0, float(_setting("speed") or 1)))
    raise AttributeError(name)


def _here():
    return os.environ["FAKE_SIM86_DIR"]


def _setting(name):
    path = os.path.join(_here(), name)
    if not os.path.exists(path):
        return None
    with open(path, encoding="utf-8") as f:
        return f.read().strip()


def _note(name, line):
    with _lock, open(os.path.join(_here(), name), "a", encoding="utf-8") as f:
        f.write(line + "\n")


class Client:
    def __init__(self):
        self.api_key = os.environ.get("SIM86_API_KEY")

    def live_url(self, run_id):
        return f"https://app.sim86.com/live/{run_id}"

    def gql(self, query, variables=None):
        return {"getSubscriptionDetails": {"creditBalanceCents": 20184, "plan": "free", "isActive": True}}

    def component(self, type_name):
        _note("looked-up", type_name)
        parts = json.loads(_setting("parts") or "{}")
        if type_name in parts:
            return {"type": type_name, **parts[type_name]}
        catalog = _setting("catalog")
        if catalog is None:
            raise ApiError(f"no part {type_name}", status=404)
        return {"type": type_name, "pins": json.loads(catalog)}

    def stop_run(self, run_id):
        _note("stopped", run_id)
        run = _runs.get(run_id)
        if run is not None:
            run._end("stopped")


class Part:
    def __init__(self, entry):
        self.id, self.type = str(entry["id"]), str(entry["type"])
        self.config = dict(entry.get("config") or {})
        self.label = entry.get("label")


class Board:
    def __init__(self, data):
        self.name = data.get("name", "")
        self.limits = data.get("limits") or {}
        self.parts = [Part(p) for p in data.get("parts") or []]
        self.wires = [
            tuple(tuple(str(end).split(".", 1)) for end in wire) for wire in data.get("wires") or []
        ]

    def part(self, part_id):
        for p in self.parts:
            if p.id == part_id:
                return p
        raise Sim86Error(f"no part {part_id!r} on {self.name}")


def load_board(path, firmware_overrides=None):
    with open(path, encoding="utf-8") as f:
        data = json.load(f)
    for part, image in (firmware_overrides or {}).items():
        if not os.path.isfile(image):
            raise Sim86Error(f"{part}: no firmware at {image}")
    return Board(data)


def check_board(board, client):
    return []


class Halt:
    def __init__(self, paused, time_ns):
        self.paused, self.time_ns = paused, time_ns


class LogLine:
    def __init__(self, t, source, line):
        self.t, self.source, self.line = t, source, line


class Serial:
    def __init__(self, run):
        self.run = run

    @property
    def lines(self):
        now_ms = self.run._now() / 1e6
        said = [LogLine(0.0, "mcu:usbserial", "ESP-ROM:esp32c3-api1-20210207")]
        s = 0
        while s * 1000 + 500 <= now_ms:
            said.append(LogLine(float(s * 1000 + 500), "mcu:usbserial", f"beat {s}"))
            s += 1
        return said + self.run._late


def _level(t):
    """The LED's level just after time t."""
    level = 0
    second, into = divmod(t, 1_000_000_000)
    for at, new in BEAT:
        if into >= at:
            level = new
    return level


VIH, VIL = 2.31, 0.99


def _held(steps, t):
    """The step of `steps` that holds at time t."""
    held = steps[0]
    for step in steps:
        if step[0] <= t:
            held = step
    return held


def _analog_level(steps, t):
    level = LOW
    for at, volts in steps:
        if at > t:
            break
        if volts >= VIH:
            level = HIGH
        elif volts <= VIL:
            level = LOW
    return level


def _analog(steps, start, to):
    """An analog net's samples over [start, to], as sim86 gives them: the
    value that holds at start, stamped with when it began, each step after
    as two points at its time, and the value at `to`."""
    held = _held(steps, start)
    points = [[float(held[0]), held[1]]]
    last = held[1]
    for at, volts in steps:
        if start < at <= to:
            points += [[float(at), last], [float(at), volts]]
            last = volts
    points.append([float(to), last])
    return {"mode": "exact", "fromNs": start, "toNs": to, "availableFromNs": start, "buckets": None,
            "points": points, "receiver": {"vdd": 3.3, "vih": VIH, "vil": VIL}}


def _edges(a, b):
    """The LED's edges in (a, b]."""
    out = []
    second = a // 1_000_000_000
    while second * 1_000_000_000 <= b:
        for at, new in BEAT:
            t = second * 1_000_000_000 + at
            if a < t <= b:
                out.append({"timeNs": t, "state": HIGH if new else LOW})
        second += 1
    return out


FLOOD_EVERY_NS = 4_000
EXACT_MAX = 1_000


def _flood():
    flood = _setting("flood")
    return json.loads(flood) if flood else None


def _every(flood):
    return flood[2] if len(flood) > 2 else FLOOD_EVERY_NS


def _beat_level(t, flood):
    """The LED's level just after time t, with the flood."""
    if flood and flood[0] <= t < flood[1]:
        k = (t - flood[0]) // _every(flood)
        return _level(flood[0]) ^ (k % 2)
    return _level(t)


def _beat_edges(a, b, flood, limit=None):
    """The LED's edges in (a, b], with the flood, as (t, level); None
    once there are more than `limit`."""
    if not flood:
        return [(e["timeNs"], 1 if e["state"] == HIGH else 0) for e in _edges(a, b)]
    f0, f1 = flood[:2]
    every = _every(flood)
    out = [(e["timeNs"], 1 if e["state"] == HIGH else 0) for e in _edges(a, b) if not f0 <= e["timeNs"] <= f1]
    k = max(1, (a - f0) // every)
    while True:
        t = f0 + k * every
        if t >= f1 or t > b:
            break
        if t > a:
            out.append((t, _beat_level(t, flood)))
            if limit is not None and len(out) > limit:
                return None
        k += 1
    if a < f1 <= b and _beat_level(f1 - 1, flood) != _level(f1):
        out.append((f1, _level(f1)))
    out.sort()
    return out


def _beat_count(a, b, flood):
    """How many times the LED changes in (a, b]."""
    if not flood:
        return len(_edges(a, b))
    f0, f1 = flood[:2]
    every = _every(flood)
    count = sum(1 for e in _edges(a, b) if not f0 <= e["timeNs"] <= f1)
    # The flood's changes are at f0 + k * every, k from 1, before f1.
    k_min = max(1, (a - f0) // every + 1)
    k_max = min((b - f0) // every, (f1 - 1 - f0) // every)
    count += max(0, k_max - k_min + 1)
    if a < f1 <= b and _beat_level(f1 - 1, flood) != _level(f1):
        count += 1
    return count


def _beat_trace(start, to, held, flood):
    """The LED's trace over [start, to]: exact while it has few enough
    edges, else a summary of power-of-two buckets."""
    initial = HIGH if _beat_level(start, flood) else LOW
    edges = _beat_edges(start, to, flood, EXACT_MAX)
    if edges is not None:
        return {"mode": "exact", "fromNs": start, "toNs": to, "exactFromNs": held, "availableFromNs": held,
                "initialState": initial,
                "edges": [{"timeNs": t, "state": HIGH if level else LOW} for t, level in edges]}
    width = 1
    while width * 1024 < to - start:
        width *= 2
    buckets = []
    at = start - start % width
    while at < to:
        buckets.append({"fromNs": at, "toNs": at + width, "changes": _beat_count(at, at + width, flood)})
        at += width
    return {"mode": "aggregate", "fromNs": start, "toNs": to, "exactFromNs": to, "availableFromNs": held,
            "initialState": initial, "edges": [], "buckets": buckets}


def _measured(spec, now):
    """One bucket of a net as `_observe(measure=...)` measures it: the
    LED's edges in [fromNs, toNs), any other net low throughout; partial
    while the board is not past its end."""
    a, b = int(spec["fromNs"]), int(spec["toNs"])
    got = {"wire": spec["wire"], "fromNs": a, "toNs": b}
    if b > now:
        got.update(partial=True, measuredToNs=now)
        return got
    if spec["wire"] == "mcu.D1":
        flood = _flood()
        edges = _beat_edges(a - 1, b - 1, flood) or []
        level = _beat_level(b - 1, flood)
        at, now_level, high = a, _beat_level(a - 1, flood) if a > 0 else _beat_level(0, flood), 0
        for t, new in edges:
            high += (t - at) * now_level
            at, now_level = t, new
        high += (b - at) * now_level
        duty = high / (b - a)
    else:
        edges, level, duty = [], 0, 0.0
    got.update(measuredToNs=b, edges=len(edges), rising=sum(1 for _, v in edges if v),
               falling=sum(1 for _, v in edges if not v), duty=duty, level="high" if level else "low")
    # As sim86 does: a bucket without edges has no list.
    if edges:
        got.update(listed=[{"timeNs": t, "level": "high" if v else "low"} for t, v in edges[:int(spec.get("list", 0))]])
    return got


class PartHandle:
    def __init__(self, run, part_id):
        self._run, self.id = run, part_id

    def set_input(self, name, value):
        values = value if isinstance(value, list) else [value]
        self._run.event(self.id, f"input:{name}=" + ",".join(str(v) for v in values))


class Run:
    def __init__(self, client, run_id, paused, board=None):
        self.board = board
        self.client, self.id = client, run_id
        self._base_ns = 0
        self._paused = paused
        self._resumed = time.monotonic()
        self._ended = None
        self._observed = []
        self._since_ns = None
        self.plan_events = []
        self.speed = float(_setting("speed") or 1)
        self._listeners = []
        self._late = []
        self._frame_listener = None
        self._plans = 0

    @classmethod
    def start(cls, board, client=None, *, duration=None, realtime=None, scenario=None, seed=None, paused=False):
        slow = _setting("slow-start")
        if slow:
            time.sleep(float(slow))
        with _lock:
            run_id = f"fake-run-{len(_runs) + 1}"
        run = cls(client or Client(), run_id, paused, board)
        _runs[run_id] = run
        _note("runs", json.dumps({"id": run_id, "duration": duration, "realtime": realtime, "paused": paused}))
        _note("configs", json.dumps({p.id: p.config for p in getattr(board, "parts", [])}))
        _note("scenarios", json.dumps(scenario))
        return run

    def _now(self):
        with _lock:
            if self._paused or self._ended is not None:
                return self._base_ns
            return self._base_ns + int((time.monotonic() - self._resumed) * self.speed * 1e9)

    def _end(self, reason):
        now = self._now()
        with _lock:
            if self._ended is not None:
                return
            self._base_ns, self._ended = now, reason
        late = _setting("late-line")
        if late is not None:
            def printed():
                time.sleep(float(late))
                line = LogLine(now / 1e6, "mcu:usbserial", "late")
                self._late.append(line)
                for cb in list(self._listeners):
                    cb(line)
            threading.Thread(target=printed, daemon=False).start()

    def on_line(self, cb):
        self._listeners.append(cb)
        if len(self._listeners) > 1 or _setting("no-push") is not None:
            return

        def push():
            told = len(self.serial.lines)
            while self._ended is None:
                time.sleep(0.01)
                lines = self.serial.lines
                for line in lines[told:]:
                    for cb in list(self._listeners):
                        cb(line)
                told = max(told, len(lines))
        threading.Thread(target=push, daemon=True).start()

    def _alive(self):
        if self._ended is not None:
            raise RunEnded(f"run {self.id} has ended ({self._ended})")

    @property
    def ended(self):
        return self._ended

    @property
    def serial(self):
        return Serial(self)

    def status(self):
        self._alive()
        return Halt(self._paused, self._now())

    def __getitem__(self, part_id):
        if self.board is not None:
            self.board.part(part_id)
        return PartHandle(self, part_id)

    def event(self, part, action, at=None):
        self._alive()
        t_ns = self._now()
        if not self._paused:
            t_ns += int(float(_setting("lag") or 0) * 1e6)
        _note("events", json.dumps({"run": self.id, "part": part, "action": action, "t_ns": t_ns}))

    def pause(self):
        self._alive()
        slow = _setting("slow-pause")
        if slow:
            time.sleep(float(slow))
        now = self._now()
        if _setting("no-hold") is not None:
            return Halt(True, now)
        with _lock:
            self._base_ns, self._paused = now, True
        _note("pauses", str(now))
        return Halt(True, now)

    def resume(self):
        self._alive()
        now = self._now()
        with _lock:
            self._base_ns, self._paused, self._resumed = now, False, time.monotonic()
        return Halt(False, now)

    def until(self, edge=None, *, kind="any", nth=1, at=None):
        self._alive()
        at_ns = max(self._now(), int(float(at) * 1e6))
        with _lock:
            self._base_ns, self._paused = at_ns, True
        return Halt(True, at_ns)

    def _request(self, frame, ok, timeout=300):
        self._alive()
        if frame.get("type") == "schedule" and ok == "schedule":
            return self._schedule(frame["plan"])
        if frame.get("type") != "until" or ok != "until":
            raise ApiError(f"the stand-in cannot {frame.get('type')!r}")
        at_ns = max(self._now(), int(frame["timeNs"]))
        with _lock:
            self._base_ns, self._paused = at_ns, True
        return {"type": "until", "haltedAtNs": at_ns}

    def _schedule(self, plan):
        if _setting("no-schedule") is not None:
            raise ApiError("the stand-in takes no plans")
        part = plan["env"]["component"]
        (step_ns, action), = plan["env"]["steps"]
        soonest = self._now() + (0 if self._paused else int(float(_setting("lag") or 0) * 1e6))
        at_ns = max(int(plan["start"]["timeNs"]) + int(step_ns), soonest)
        with _lock:
            self._plans += 1
            number = self._plans

        def done():
            while self._ended is None and self._now() < at_ns:
                time.sleep(0.002)
            if self._ended is not None:
                return
            _note("events", json.dumps({"run": self.id, "part": part, "action": action, "t_ns": at_ns}))
            listener = self._frame_listener
            if listener is not None:
                listener({"type": "fault_event", "event": "acted", "plan": number, "action": action,
                          "atNs": at_ns, "done": False, "paused": False, "edgeAtNs": None})
        threading.Thread(target=done, daemon=True).start()
        return {"type": "schedule", "plan": number}

    def observe(self, *pins):
        self._alive()
        refused = _setting("refuse-observe")
        if refused is not None and refused in pins:
            raise Sim86Error(f"no net {refused}")
        if len(set(self._observed) | set(pins)) > 64:
            raise Sim86Error("at most 64 nets can be observed at once")
        _note("observed", json.dumps(list(pins)))
        if self._since_ns is None:
            self._since_ns = self._now()
        self._observed.extend(p for p in pins if p not in self._observed)

    def watch(self, *pins):
        self.observe(*pins)

    def _observe(self, window_ns, end_ns=None, pixels=1024, measure=None):
        self._alive()
        if not 1 <= int(window_ns) <= KEEPS_NS:
            raise Sim86Error("Observe view requires windowNs 1..10000000000")
        if _setting("hang-observe") is not None and not self._paused:
            while True:
                time.sleep(0.1)
        now = self._now()
        to = now if end_ns is None else min(int(end_ns), now)
        start = max(0, to - int(window_ns))
        held = max(self._since_ns or 0, now - KEEPS_NS)
        analog = json.loads(_setting("analog") or "{}")
        wires = []
        for pin in self._observed:
            beat = pin == "mcu.D1"
            steps = analog.get(pin)
            if steps:
                initial = _analog_level(steps, start)
                edges, level = [], initial
                for at, _ in steps:
                    new = _analog_level(steps, at)
                    if start < at <= to and new != level:
                        edges.append({"timeNs": at, "state": new})
                        level = new
            elif beat:
                wires.append({"id": pin, "wireTrace": _beat_trace(start, to, held, _flood()),
                              "analog": _analog([[0, 0.0]], start, to)})
                continue
            else:
                initial = LOW
                edges = []
            wires.append({"id": pin, "wireTrace": {
                "mode": "exact",
                "fromNs": start,
                "toNs": to,
                "exactFromNs": held,
                "availableFromNs": held,
                "initialState": initial,
                "edges": edges,
            }, "analog": _analog(steps or [[0, 0.0]], start, to)})
        slow = _setting("slow-look" if end_ns is None else "slow-read")
        if not self._paused:
            _note("looks", str(int(time.time() * 1000)))
        if slow is not None and not self._paused:
            time.sleep(float(slow) / 1000)
        out = {"simulationTimeNs": now, "wires": wires}
        if measure is not None and _setting("measure") is not None:
            _note("measures", json.dumps([[m["wire"], m["fromNs"]] for m in measure]))
            if len(measure) > 64:
                # As sim86 does.
                raise Sim86Error("At most 64 measurements")
            out["measured"] = [_measured(m, now) for m in measure]
        return out

    def stop(self):
        if self._ended is None:
            self.client.stop_run(self.id)

    def close(self):
        pass
