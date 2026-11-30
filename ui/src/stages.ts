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
export const allStagesListed: [MissingStages] extends [never] ? true : never =
  true;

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

/** The nine stages in four groups, in the order people work through them. */
export const STAGE_GROUPS: { label: string; stages: Stage[] }[] = [
  { label: "Understand", stages: ["journey", "topology", "code"] },
  { label: "Assess risk", stages: ["service_view", "fmea"] },
  { label: "Measure and agree", stages: ["sli", "baseline", "slo"] },
  { label: "Show", stages: ["dashboard"] },
];

/** One plain sentence on what each stage is for. */
export const STAGE_PURPOSE: Record<Stage, string> = {
  journey: "Describe the user journey you want to protect, step by step.",
  topology:
    "See the services the journey runs through and how they call each other.",
  code: "Review the components found in the code and what they do.",
  service_view: "See which services matter most to the journey.",
  fmea: "Review how each part could fail and how bad it would be.",
  sli: "Choose the measurements that tell you users are happy.",
  baseline: "Run a simulation to see how those measurements behave today.",
  slo: "Pick a target, agree it, and write the error budget policy.",
  dashboard: "Watch the agreed target and its error budget.",
};
