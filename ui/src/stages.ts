import type { Stage, StageStatus } from "./api/types";

/** The nine stages in pipeline order. Each entry must be a stage in the API contract, and
 *  `AllStagesListed` below fails to compile if the contract has a stage this list lacks. The
 *  `Record` types for labels fail to compile on a stage or status that is added or removed. */
export const STAGE_ORDER = [
  "journey",
  "topology",
  "code",
  "service_view",
  "fmea",
  "sli",
  "baseline",
  "slo",
  "dashboard",
] as const satisfies readonly Stage[];

type MissingStages = Exclude<Stage, (typeof STAGE_ORDER)[number]>;
/** Compile-time check: becomes `never` (an error) if STAGE_ORDER omits a stage from the contract. */
export const allStagesListed: [MissingStages] extends [never] ? true : never = true;

export const STAGE_LABELS: Record<Stage, string> = {
  journey: "Journey",
  topology: "Topology",
  code: "Code",
  service_view: "Service view",
  fmea: "FMEA",
  sli: "SLIs",
  baseline: "Baseline",
  slo: "SLO",
  dashboard: "Dashboard",
};

/** The API says `pending`; people read "Not started". */
export const STATUS_LABELS: Record<StageStatus, string> = {
  pending: "Not started",
  running: "Running",
  awaiting_approval: "Awaiting approval",
  approved: "Approved",
  failed: "Failed",
};

export function isStage(value: string | undefined): value is Stage {
  return STAGE_ORDER.some((s) => s === value);
}
