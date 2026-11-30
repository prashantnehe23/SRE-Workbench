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
  // Baselines and SLO agreements are records, not stage runs (owner decision, 30 Nov 2026): gates 3
  // and 4 are judged from them by the server, so these two steps take their state from the gate too.
  { id: "sli", label: "SLIs", stages: ["sli", "baseline"], stateFrom: ["sli"], gate: 3 },
  { id: "slo", label: "SLOs", stages: ["slo"], stateFrom: [], gate: 4 },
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

/** What the server says about a step's gate (S13.2), as far as the state needs it. */
export interface GateView {
  step: string;
  passed: boolean;
  awaiting: string[];
  blockers: { code: string }[];
}

/** The state shown for a step: from its stages, corrected by its gate. A gate the server judges
 *  passed is approved; a step whose stages are all approved but whose gate is not passed (gate 3
 *  waiting for baselines) is still a draft; a step with no stage of its own (SLOs) is not started
 *  until the gate before it is passed, then a draft until its own passes. */
export function shownState(step: Step, statuses: (StageStatus | undefined)[], gate: GateView | undefined): StepState | null {
  const fromStages = stepState(statuses);
  if (!gate) return fromStages;
  if (gate.passed) return "approved";
  if (fromStages === "approved") return "draft";
  if (fromStages) return fromStages;
  if (step.stateFrom.length > 0) return null;
  return gate.blockers.some((b) => b.code === "previous_gate") ? "not_started" : "draft";
}
