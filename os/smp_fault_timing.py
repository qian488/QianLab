"""Correlate IRQ swap-in request timings from benchmark traces."""

from collections import defaultdict
from itertools import pairwise
from math import ceil
from statistics import median


EVENT_PHASES = {
    "swap-request": "request",
    "swap-submit": "submit",
    "swap-device": "device-complete",
    "swap-publish": "publish",
    "swap-cancel": "cancel",
}
STAGES = ("fault", "request", "submit", "device-complete", "publish", "first-resume")
INTERVALS = tuple((start, end, f"{start}-to-{end}") for start, end in pairwise(STAGES))
REQUIRED_INTERVALS = tuple(name for _, _, name in INTERVALS[1:])
ATA_DURATIONS = ("swap-ata-select", "swap-ata-loan", "swap-ata-return")
ATA_DISPATCH = "swap-completion-dispatch"


def analyze(events, entries, clock, event_time, latency, require):
    requests = {}
    stops = defaultdict(list)
    resumed = defaultdict(list)
    for ticket, entry in entries:
        resumed[ticket].append(entry)
    for event in events:
        if event["kind"] == "stop":
            stops[event["cpu"], event["pid"]].append(event)
        elif phase := EVENT_PHASES.get(event["kind"]):
            ticket = event["id"]
            observed = requests.setdefault(ticket, {})
            require(ticket > 0 and phase not in observed, f"duplicate or invalid swap {phase} for ticket {ticket}")
            observed[phase] = event
    if not requests:
        return None

    timelines = []
    complete = 0
    for ticket, observed in sorted(requests.items()):
        request = observed.get("request")
        if request and request["pid"]:
            preceding = stops[request["cpu"], request["pid"]]
            if stop := next((event for event in reversed(preceding) if event["seq"] < request["seq"]), None):
                observed["fault"] = stop
        if resumed[ticket]:
            require("publish" in observed, f"swapped task resumed before recorded publication of ticket {ticket}")
            observed["first-resume"] = min(resumed[ticket], key=lambda entry: event_time(entry, clock))
        require(not ("publish" in observed and "cancel" in observed),
                f"swap ticket {ticket} was both published and cancelled")

        # The ends of a trace can fall inside a request. Every stage between
        # recorded endpoints still belongs to the same successful chain.
        stages = [stage for stage in STAGES[1:] if stage in observed]
        if stages and "cancel" not in observed:
            start, end = STAGES.index(stages[0]), STAGES.index(stages[-1])
            missing = [stage for stage in STAGES[start:end] if stage not in observed]
            require(not missing, f"swap ticket {ticket} has missing stages {missing}")

        causal_order = [observed[stage] for stage in (*STAGES, "cancel") if stage in observed]
        for earlier, later in pairwise(causal_order):
            if earlier["cpu"] == later["cpu"]:
                require(earlier["seq"] < later["seq"], f"swap ticket {ticket} stages are out of order")
            latency(earlier, later, clock, require)
        intervals = {
            name: latency(observed[start], observed[end], clock, require)
            for start, end, name in INTERVALS if start in observed and end in observed
        }
        complete += all(name in intervals for name in REQUIRED_INTERVALS)
        timelines.append({
            "ticket": ticket,
            "requester_pid": request["pid"] or None if request else None,
            "retry_of": request["value"] or None if request else None,
            "first_resumed_pid": observed["first-resume"]["pid"] if "first-resume" in observed else None,
            "timestamps": {stage: event_time(event, clock) for stage, event in observed.items()},
            "intervals": intervals,
        })
    return {"unit": clock["unit"], "complete_requests": complete, "requests": timelines}


def summarize(traces):
    samples = defaultdict(lambda: defaultdict(list))
    for trace in traces:
        if timing := trace.get("swap_fault_timing"):
            for request in timing["requests"]:
                for interval, elapsed in request["intervals"].items():
                    samples[timing["unit"]][interval].append(elapsed)
    result = {}
    for unit, intervals in samples.items():
        result[unit] = {}
        for interval, values in intervals.items():
            ordered = sorted(values)
            count = len(ordered)
            result[unit][interval] = {
                "p50": median(ordered),
                "p95": ordered[ceil(0.95 * count) - 1],
                "p99": ordered[ceil(0.99 * count) - 1],
                "count": count,
            }
    return result


def report_rows(configs):
    rows = []
    for config, data in configs.items():
        for unit, durations in data["summary"].get("swap_fault_timing", {}).items():
            for _, _, phase in INTERVALS:
                if summary := durations.get(phase):
                    rows.append(f"| {config} | {phase} | {unit} | {summary['count']} | "
                                f"{summary['p50']:g} | {summary['p95']:g} | {summary['p99']:g} |")
    if not rows:
        return []
    return [
        "",
        "IRQ swap-in phase durations use matching ticket IDs. A resume marks the first re-entry "
        "into user mode. PIT and TSC durations retain their original units.",
        "",
        "| Configuration | Phase | Unit | Samples | p50 | p95 | p99 |",
        "| --- | --- | --- | ---: | ---: | ---: | ---: |",
        *rows,
    ]


def first_later_report_rows(configs):
    rows = []
    for config, data in configs.items():
        samples = defaultdict(lambda: {"first": [], "later": []})
        for trace in data["traces"]:
            if not (timing := trace.get("swap_fault_timing")):
                continue
            completed = sorted(
                (request for request in timing["requests"] if all(
                    interval in request["intervals"] for interval in REQUIRED_INTERVALS
                )),
                key=lambda request: (request["timestamps"]["publish"], request["ticket"]),
            )
            markers = defaultdict(list)
            for event in trace.get("events", ()):
                if event["kind"] in (*ATA_DURATIONS, ATA_DISPATCH, "swap-publish"):
                    markers[event["id"], event["kind"]].append(event)
            for index, request in enumerate(completed):
                cohort = "first" if index == 0 else "later"
                ticket = request["ticket"]
                for phase, elapsed in request["intervals"].items():
                    samples[phase, timing["unit"]][cohort].append(elapsed)
                for phase in ATA_DURATIONS:
                    matched = markers[ticket, phase]
                    if len(matched) == 1:
                        samples[phase, "tsc"][cohort].append(matched[0]["value"])
                dispatches = markers[ticket, ATA_DISPATCH]
                publications = markers[ticket, "swap-publish"]
                if len(dispatches) == len(publications) == 1:
                    start, end = dispatches[0], publications[0]
                    if start["cpu"] == end["cpu"] and start["seq"] < end["seq"] and start["tsc"] <= end["tsc"]:
                        samples["completion-dispatch-to-publish", "tsc"][cohort].append(end["tsc"] - start["tsc"])
        for (phase, unit), cohorts in samples.items():
            first, later = (
                f"{median(values):g} ({len(values)})" if values else "—" for values in cohorts.values()
            )
            rows.append(f"| {config} | {phase} | {unit} | {first} | {later} |")
    if not rows:
        return []
    return [
        "",
        "## First and later completed swap-ins",
        "",
        "Each diagnostic boot contributes its first completed request in publication order and any later "
        "completed requests. A completed chain runs from request through first user resume. ATA markers "
        "use local TSC durations where recorded.",
        "",
        "| Configuration | Phase | Unit | First p50 (samples) | Later p50 (samples) |",
        "| --- | --- | --- | ---: | ---: |",
        *rows,
    ]
