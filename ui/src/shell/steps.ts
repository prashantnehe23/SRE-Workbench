// S13.1: the six steps of "Design reliability" over the nine pipeline stages (E13 ground rules). The
// stages and their per-stage approvals do not change; the UI only groups them.
import type { Stage, StageStatus } from "../api/types";

export type StepId = "journey" | "ingest" | "topology" | "fmea" | "sli" | "slo";

export interface Step {
  id: StepId;
  label: string;
  /** The stages this step groups, in order. A step opens at its first stage. */
  stages: Stage[];
  /** The stages its state comes from. Ingest has no stage of its own: what was brought in is
   *  accepted with the topology stage, so its state follows that stage (until S13.6). */
  stateFrom: Stage[];
  /** The gate (1 to 4) that approves the step's stages, if it has one. */
  gate: number | null;
}

export const STEPS: Step[] = [
  { id: "journey", label: "Journey", stages: ["journey"], stateFrom: ["journey"], gate: null },
  { id: "ingest", label: "Ingest", stages: [], stateFrom: ["topology"], gate: null },
  {
    id: "topology",
    label: "Topology",
    stages: ["topology", "code", "service_view"],
    stateFrom: ["topology", "code", "service_view"],
    gate: 1,
  },
  { id: "fmea", label: "Failure modes", stages: ["fmea"], stateFrom: ["fmea"], gate: 2 },
  { id: "sli", label: "SLIs", stages: ["sli", "baseline"], stateFrom: ["sli", "baseline"], gate: 3 },
  { id: "slo", label: "SLOs", stages: ["slo"], stateFrom: ["slo"], gate: 4 },
];

/** The step a stage belongs to. The dashboard belongs to none: it has its own menu entry. */
export function stepOf(stage: Stage): Step | undefined {
  return STEPS.find((s) => s.stages.includes(stage));
}

export type StepState = "not_started" | "draft" | "needs_approval" | "approved" | "failed";

export const STEP_STATE_TEXT: Record<StepState, string> = {
  not_started: "Not started",
  draft: "Draft",
  needs_approval: "Needs approval",
  approved: "Approved",
  failed: "Failed",
};

/** A step's state from its stages' statuses. A failure shows first; approved only when every stage
 *  is; needs approval when one waits for a person; not started when nothing has started; anything
 *  else is a draft. `null` while any status is unknown. */
export function stepState(statuses: (StageStatus | undefined)[]): StepState | null {
  if (statuses.length === 0 || statuses.some((s) => s === undefined)) return null;
  if (statuses.includes("failed")) return "failed";
  if (statuses.every((s) => s === "approved")) return "approved";
  if (statuses.includes("awaiting_approval")) return "needs_approval";
  if (statuses.every((s) => s === "pending")) return "not_started";
  return "draft";
}
