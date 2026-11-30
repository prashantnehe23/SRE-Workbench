// S13.2: the strip of the six design steps across the top of a step, as in the redesign: each step
// with its state and gate number; clicking a step opens it.
import { useEffect, useRef } from "react";
import type { Stage, StageState } from "../api/types";
import type { Load } from "../load";
import { type Route, routePath } from "../router";
import { type GateView, STEPS, STEP_STATE_TEXT, type Step, shownState } from "./steps";

function open(step: Step, projectId: string): Route {
  const first = step.stages[0];
  return first ? { projectId, stage: first } : { projectId, stage: null, view: "ingest" };
}

/** The step a route is on, if it is on one. */
export function currentStep(route: Route): Step | undefined {
  if (route.view === "ingest") return STEPS.find((s) => s.id === "ingest");
  const stage = route.stage;
  return stage ? STEPS.find((s) => s.stages.includes(stage)) : undefined;
}

export function StepStrip({
  route,
  stages,
  navigate,
  gates,
}: {
  route: Route;
  stages: Load<StageState[]>;
  navigate: (r: Route) => void;
  gates?: GateView[];
}) {
  const projectId = route.projectId;
  const here = currentStep(route);
  const strip = useRef<HTMLElement>(null);
  // On a narrow screen the strip scrolls: bring the open step into view.
  useEffect(() => {
    const on = strip.current?.querySelector<HTMLElement>('[aria-current="step"]');
    on?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  }, [here?.id]);
  if (!projectId || !here) return null;
  const byStage = new Map<Stage, StageState>(stages.state === "ready" ? stages.value.map((s) => [s.stage, s]) : []);
  return (
    <nav aria-label="Design steps" className="life" ref={strip}>
      {STEPS.map((step) => {
        const state = shownState(
          step,
          step.stateFrom.map((s) => byStage.get(s)?.status),
          gates?.find((g) => g.step === step.id),
        );
        const to = open(step, projectId);
        return (
          <a
            key={step.id}
            href={routePath(to)}
            aria-current={step === here ? "step" : undefined}
            className={step === here ? "on" : undefined}
            onClick={(e) => {
              e.preventDefault();
              navigate(to);
            }}
          >
            <span className="lname">
              <span className="strip-name">{step.label}</span>
              {step.gate !== null && <span className="gate">G{step.gate}</span>}
            </span>
            <span className="lstate" data-state={state ?? undefined}>
              {state ? STEP_STATE_TEXT[state] : "Status unavailable"}
            </span>
          </a>
        );
      })}
    </nav>
  );
}
