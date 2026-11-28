import { describe, expect, it } from "vitest";
import { STAGE_LABELS, STAGE_ORDER, STATUS_LABELS } from "./stages";

describe("stage tables", () => {
  it("list every stage exactly once, in the same set as the labels", () => {
    expect(new Set(STAGE_ORDER).size).toBe(STAGE_ORDER.length);
    expect([...STAGE_ORDER].sort()).toEqual(Object.keys(STAGE_LABELS).sort());
  });

  it("start with the journey and end with the dashboard", () => {
    expect(STAGE_ORDER[0]).toBe("journey");
    expect(STAGE_ORDER[STAGE_ORDER.length - 1]).toBe("dashboard");
  });

  it("have a label for every status", () => {
    expect(Object.keys(STATUS_LABELS).sort()).toEqual(["approved", "awaiting_approval", "failed", "pending", "running"]);
  });
});
