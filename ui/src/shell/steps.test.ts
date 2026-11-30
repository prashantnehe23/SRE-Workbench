// S13.1: the six design steps over the nine stages, and the state of each step, derived from the
// statuses of its stages. Checked over every combination of statuses.
import { describe, expect, it } from "vitest";
import type { Stage, StageStatus } from "../api/types";
import { parseRoute, routePath } from "../router";
import { STAGE_ORDER } from "../stages";
import { STEPS, STEP_STATE_TEXT, stepOf, stepState } from "./steps";

const STATUSES: StageStatus[] = ["pending", "running", "awaiting_approval", "approved", "failed"];

/** Every combination of `n` statuses. */
function combos(n: number): StageStatus[][] {
  if (n === 0) return [[]];
  return combos(n - 1).flatMap((rest) => STATUSES.map((s) => [s, ...rest]));
}

describe("the six design steps", () => {
  it("are the redesign's six, in order, with four gates", () => {
    expect(STEPS.map((s) => s.label)).toEqual(["Journey", "Ingest", "Topology", "Failure modes", "SLIs", "SLOs"]);
    expect(STEPS.map((s) => s.gate)).toEqual([null, null, 1, 2, 3, 4]);
  });

  it("group the stages as the backlog says, and every stage but the dashboard belongs to one step", () => {
    const groups = Object.fromEntries(STEPS.map((s) => [s.id, s.stages]));
    expect(groups).toEqual({
      journey: ["journey"],
      ingest: [],
      topology: ["topology", "code", "service_view"],
      fmea: ["fmea"],
      sli: ["sli", "baseline"],
      slo: ["slo"],
    });
    for (const stage of STAGE_ORDER) {
      if (stage === "dashboard") expect(stepOf(stage), stage).toBeUndefined();
      else expect(stepOf(stage as Stage)?.stages, stage).toContain(stage);
    }
  });
});

describe("a step's state, over every combination of its stages' statuses", () => {
  for (const n of [1, 2, 3]) {
    it(`for ${n} stage(s): ${STATUSES.length ** n} combinations`, () => {
      for (const statuses of combos(n)) {
        const state = stepState(statuses);
        const has = (s: StageStatus) => statuses.includes(s);
        const all = (s: StageStatus) => statuses.every((x) => x === s);
        const label = statuses.join(",");
        // A failure anywhere in the group is what the step shows first.
        expect(state === "failed", label).toBe(has("failed"));
        // Approved only when every stage is approved.
        expect(state === "approved", label).toBe(all("approved"));
        // Not started only when nothing has started.
        expect(state === "not_started", label).toBe(all("pending"));
        // Needs approval when a stage waits for a person and nothing failed.
        expect(state === "needs_approval", label).toBe(!has("failed") && has("awaiting_approval"));
        // Anything else is work in progress.
        expect(state === "draft", label).toBe(
          !has("failed") && !all("approved") && !all("pending") && !has("awaiting_approval"),
        );
        expect(state && STEP_STATE_TEXT[state]).toBeTruthy();
      }
    });
  }

  it("is unknown while any status is unknown", () => {
    expect(stepState(["approved", undefined])).toBeNull();
    expect(stepState([])).toBeNull();
  });
});

describe("the Ingest step's path", () => {
  it("round-trips through the router", () => {
    const route = parseRoute("/projects/p1/ingest");
    expect(route).toMatchObject({ projectId: "p1", stage: null, view: "ingest" });
    expect(routePath(route)).toBe("/projects/p1/ingest");
  });
});
