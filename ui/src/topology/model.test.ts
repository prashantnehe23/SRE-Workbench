import { describe, expect, it } from "vitest";
import { call, topology } from "../test-support/topology";
import { describe as detail, toElements, toModel } from "./model";

describe("the model", () => {
  it("lists services and calls with their facts", () => {
    const m = toModel(topology());
    expect(m.services.map((s) => s.name)).toEqual(["checkout", "payment", "kafka"]);
    expect(m.calls).toHaveLength(2);
    expect(m.calls[0]).toMatchObject({ fromName: "checkout", toName: "payment", mode: "sync", protocol: "grpc", callCount: 10 });
  });

  it("marks conflicted and declared-only calls", () => {
    const m = toModel(topology());
    const payment = m.calls.find((c) => c.toName === "payment");
    const kafka = m.calls.find((c) => c.toName === "kafka");
    expect(payment).toMatchObject({ conflicted: true, declaredOnly: false });
    expect(kafka).toMatchObject({ conflicted: false, declaredOnly: true });
  });

  it("does not call a manifest edge declared-only unless it was observed zero times", () => {
    const t = topology();
    t.edges = [call("checkout", "kafka", { count: null, env: { source: "manifest" } })];
    expect(toModel(t).calls[0]?.declaredOnly).toBe(false);
  });
});

describe("component-level calls", () => {
  it("are not listed or drawn as service calls", () => {
    const t = topology();
    t.edges.push({
      ...call("checkout", "payment"),
      id: "CALLS|component:checkout.call.payment.Charge|service:payment",
      from: "component:checkout.call.payment.Charge",
    });
    const m = toModel(t);
    expect(m.calls).toHaveLength(2);
    expect(m.calls.some((c) => c.from.startsWith("component:"))).toBe(false);
  });
});

describe("the drawn elements", () => {
  it("makes sync and async edges differ in class and in label, not only in colour", () => {
    const els = toElements(toModel(topology()));
    const edge = (to: string) => els.find((e) => e.group === "edges" && e.data.target === `service:${to}`);
    expect(edge("payment")?.classes).toContain("sync");
    expect(edge("kafka")?.classes).toContain("async");
    expect(edge("kafka")?.data.label).toContain("async");
    expect(edge("payment")?.data.label).not.toContain("async");
  });

  it("marks a conflicted edge (labelled) and a declared-only edge (dotted)", () => {
    const els = toElements(toModel(topology()));
    const payment = els.find((e) => e.data.id === "CALLS|service:checkout|service:payment");
    const kafka = els.find((e) => e.data.id === "CALLS|service:checkout|service:kafka");
    expect(payment?.classes).toContain("conflicted");
    expect(payment?.data.label).toContain("conflict");
    expect(kafka?.classes).toContain("declared-only");
    expect(kafka?.data.label).not.toContain("declared only");
  });

  it("classes a node by the source of its fact", () => {
    const els = toElements(toModel(topology()));
    expect(els.find((e) => e.data.id === "service:kafka")?.classes).toContain("source-manifest");
    expect(els.find((e) => e.data.id === "service:payment")?.classes).toContain("source-trace");
  });

  it("drops an edge whose end is not on the screen rather than crash the graph", () => {
    const t = topology();
    t.edges.push(call("checkout", "ghost"));
    const els = toElements(toModel(t));
    expect(els.filter((e) => e.group === "edges")).toHaveLength(2);
  });
});

describe("what a click opens", () => {
  it("a service shows source, confidence, status and its evidence (R1)", () => {
    const d = detail(topology(), { type: "node", id: "service:kafka" });
    expect(d?.title).toBe("kafka");
    const get = (l: string) => d?.facts.find((f) => f.label === l)?.value;
    expect(get("Source")).toBe("manifest");
    expect(get("Confidence")).toBe("0.70");
    expect(get("Status")).toBe("proposed");
    expect(get("Evidence")).toBe("evidence:trace:1");
    expect(d?.evidence).toEqual({ id: "evidence:trace:1", name: "trace aaaa span bbbb" });
  });

  it("a call shows mode, protocol, count, its facts, its conflicts and what each lost", () => {
    const d = detail(topology(), { type: "edge", id: "CALLS|service:checkout|service:payment" });
    expect(d?.title).toBe("checkout → payment");
    const get = (l: string) => d?.facts.find((f) => f.label === l)?.value;
    expect(get("Mode")).toBe("sync");
    expect(get("Protocol")).toBe("grpc");
    expect(get("Observed calls")).toBe("10");
    expect(get("Source")).toBe("trace");
    expect(d?.conflicts).toEqual([
      {
        id: "conflict:1",
        reason: "the manifest declares http; the traces show grpc",
        losing: { id: "evidence:manifest:x", name: "compose.yaml: services.checkout.environment.EMAIL_ADDR" },
      },
    ]);
  });

  it("a declared-only call says so, and an async one says the caller does not wait", () => {
    const d = detail(topology(), { type: "edge", id: "CALLS|service:checkout|service:kafka" });
    expect(d?.notices.join(" ")).toContain("Declared, not observed");
    expect(d?.notices.join(" ")).toContain("does not wait");
  });

  it("an evidence node shows where it points", () => {
    const trace = detail(topology(), { type: "evidence", id: "evidence:trace:1" });
    expect(trace?.facts).toEqual(expect.arrayContaining([{ label: "Trace", value: "aaaa" }, { label: "Span", value: "bbbb" }]));
    const manifest = detail(topology(), { type: "evidence", id: "evidence:manifest:x" });
    expect(manifest?.facts).toEqual(
      expect.arrayContaining([{ label: "File", value: "compose.yaml" }, { label: "Key", value: "services.checkout.environment.EMAIL_ADDR" }]),
    );
    expect(manifest?.facts.some((f) => f.label === "Source")).toBe(true);
  });

  it("nothing selected, or something that is not there, opens nothing", () => {
    expect(detail(topology(), null)).toBeNull();
    expect(detail(topology(), { type: "node", id: "service:ghost" })).toBeNull();
    expect(detail(topology(), { type: "edge", id: "nope" })).toBeNull();
    expect(detail(topology(), { type: "evidence", id: "nope" })).toBeNull();
  });
});
