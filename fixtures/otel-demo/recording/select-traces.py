#!/usr/bin/env python3
"""Turn the collector's raw output into the committed fixture `traces.otlp.json`.

Input : recording/out/traces.jsonl  (one OTLP JSON ExportTraceServiceRequest per line)
Output: traces.otlp.json            (one OTLP JSON document: {"resourceSpans": [...]})

Selection rule (also written in fixtures/README.md):
  * keep every trace that contains the checkout service's PlaceOrder span;
  * keep the traces that hold a span linked to one of those traces (the Kafka consumers run in
    their own traces and are joined to the checkout trace by span links), but at most
    MAX_DELIVERIES_KEPT traces per checkout trace and consumer service, earliest first (one of
    those traces can still hold several spans). While the
    `kafkaQueueProblems` flag was on, checkout published each order 101 times, and keeping every
    delivery would add tens of thousands of identical spans;
  * keep the first NON_CHECKOUT_TRACES of the remaining traces, in time order, as ordinary
    browsing traffic;
  * drop everything else.
Spans are copied unchanged and regrouped by resource and instrumentation scope.
Standard library only.
"""
import json
import sys
from collections import OrderedDict

NON_CHECKOUT_TRACES = 100
MAX_DELIVERIES_KEPT = 5


def service_name(resource):
    for kv in resource.get("attributes", []):
        if kv.get("key") == "service.name":
            return kv.get("value", {}).get("stringValue", "")
    return ""


def load(path):
    batches = []
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if line:
                batches.append(json.loads(line))
    return batches


def main(src, dst):
    batches = load(src)
    first_seen = OrderedDict()  # traceId -> earliest start time
    checkout = set()
    for b in batches:
        for rs in b.get("resourceSpans", []):
            svc = service_name(rs.get("resource", {}))
            for ss in rs.get("scopeSpans", []):
                for s in ss.get("spans", []):
                    t = s["traceId"]
                    start = int(s.get("startTimeUnixNano", 0))
                    if t not in first_seen or start < first_seen[t]:
                        first_seen[t] = start
                    if svc == "checkout" and "PlaceOrder" in s.get("name", ""):
                        checkout.add(t)
    # Traces joined to a checkout trace by a span link, with the (checkout trace, service) pairs
    # they belong to.
    linked_to = {}
    for b in batches:
        for rs in b.get("resourceSpans", []):
            svc = service_name(rs.get("resource", {}))
            for ss in rs.get("scopeSpans", []):
                for s in ss.get("spans", []):
                    for link in s.get("links", []):
                        if link.get("traceId") in checkout:
                            linked_to.setdefault(s["traceId"], set()).add((link["traceId"], svc))
    kept_per_pair = {}
    linked = set()
    for t in sorted((t for t in linked_to if t not in checkout), key=lambda t: first_seen[t]):
        pairs = linked_to[t]
        if any(kept_per_pair.get(p, 0) < MAX_DELIVERIES_KEPT for p in pairs):
            linked.add(t)
            for p in pairs:
                kept_per_pair[p] = kept_per_pair.get(p, 0) + 1
    dropped = len(linked_to) - len(linked)
    others = sorted((t for t in first_seen if t not in checkout and t not in linked_to), key=lambda t: first_seen[t])
    keep = set(checkout) | linked | set(others[:NON_CHECKOUT_TRACES])

    groups = OrderedDict()  # (resource, scope) -> {"resource":..., "scope":..., "spans": []}
    for b in batches:
        for rs in b.get("resourceSpans", []):
            resource = rs.get("resource", {})
            for ss in rs.get("scopeSpans", []):
                spans = [s for s in ss.get("spans", []) if s["traceId"] in keep]
                if not spans:
                    continue
                scope = ss.get("scope", {})
                key = (json.dumps(resource, sort_keys=True), json.dumps(scope, sort_keys=True))
                g = groups.setdefault(key, {"resource": resource, "scope": scope, "spans": []})
                g["spans"].extend(spans)

    resource_spans = OrderedDict()
    for (rkey, _), g in groups.items():
        g["spans"].sort(key=lambda s: (int(s.get("startTimeUnixNano", 0)), s["spanId"]))
        entry = resource_spans.setdefault(rkey, {"resource": g["resource"], "scopeSpans": []})
        entry["scopeSpans"].append({"scope": g["scope"], "spans": g["spans"]})

    doc = {"resourceSpans": list(resource_spans.values())}
    with open(dst, "w", encoding="utf-8") as f:
        json.dump(doc, f, separators=(",", ":"))
        f.write("\n")
    total = sum(len(ss["spans"]) for rs in doc["resourceSpans"] for ss in rs["scopeSpans"])
    print(f"checkout traces kept: {len(checkout)}; linked consumer traces kept: {len(linked)} (dropped {dropped} repeat deliveries); other traces kept: {min(len(others), NON_CHECKOUT_TRACES)}; spans: {total}", file=sys.stderr)


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("usage: select-traces.py recording/out/traces.jsonl traces.otlp.json")
    main(sys.argv[1], sys.argv[2])
