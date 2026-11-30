// S13.1: the left menu, as in the redesign (docs/ux/workbench-redesign.html): Overview, the six
// "Design reliability" steps with their state, Dashboard and Settings, and the Operate items, which
// are designed later (X9 to X11) and not yet available.
import type { ReactNode } from "react";
import type { Stage, StageState } from "../api/types";
import type { Load } from "../load";
import { type Route, routePath } from "../router";
import { STAGE_LABELS, STATUS_LABELS } from "../stages";
import { type GateView, STEPS, STEP_STATE_TEXT, type Step, type StepId, shownState, stepOf } from "./steps";

type IconName = StepId | "overview" | "dashboard" | "settings" | "incidents" | "toil" | "alerts";

/** Line icons drawn in the current text colour, so they follow the theme. */
const ICON: Record<IconName, ReactNode> = {
  overview: <path d="M2 2h5v5H2zM9 2h5v3H9zM9 7h5v7H9zM2 9h5v5H2z" />,
  journey: (
    <>
      <circle cx="3" cy="12" r="1.6" />
      <circle cx="13" cy="4" r="1.6" />
      <path d="M4.5 11C8 11 6 5 11.5 5" fill="none" />
    </>
  ),
  ingest: <path d="M8 2v8M5 7l3 3 3-3M3 12h10" fill="none" />,
  topology: (
    <>
      <circle cx="4" cy="8" r="1.8" />
      <circle cx="12" cy="4" r="1.8" />
      <circle cx="12" cy="12" r="1.8" />
      <path d="M5.6 7.2l4.8-2.4M5.6 8.8l4.8 2.4" fill="none" />
    </>
  ),
  fmea: (
    <>
      <path d="M8 2l6 11H2z" fill="none" />
      <path d="M8 6.5v3M8 11.2v.3" fill="none" />
    </>
  ),
  sli: <path d="M2 13h12M3 10l3-3 3 2 4-5" fill="none" />,
  slo: (
    <>
      <circle cx="8" cy="8" r="5.5" fill="none" />
      <path d="M8 4.5V8l2.5 1.5" fill="none" />
    </>
  ),
  dashboard: <path d="M2 13h12M4 13V8M8 13V4M12 13V9" fill="none" />,
  settings: (
    <>
      <circle cx="8" cy="8" r="2.2" fill="none" />
      <path d="M8 1.5v2M8 12.5v2M1.5 8h2M12.5 8h2M3.4 3.4l1.4 1.4M11.2 11.2l1.4 1.4M3.4 12.6l1.4-1.4M11.2 4.8l1.4-1.4" fill="none" />
    </>
  ),
  incidents: <path d="M8 2v2M3.5 4.5l1.4 1.4M12.5 4.5l-1.4 1.4M4 13h8l-1-5H5z" fill="none" />,
  toil: <path d="M3 13l5-5M9 3a3 3 0 103 4l-4 1z" fill="none" />,
  alerts: <path d="M4 11V7a4 4 0 018 0v4l1 1.5H3zM6.5 14h3" fill="none" />,
};

function Icon({ name }: { name: IconName }) {
  return (
    <svg className="nav-icon" width="16" height="16" viewBox="0 0 16 16" fill="currentColor" stroke="currentColor" strokeWidth="1.3" aria-hidden="true">
      {ICON[name]}
    </svg>
  );
}

const OPERATE: { id: "incidents" | "toil" | "alerts"; label: string }[] = [
  { id: "incidents", label: "Incidents & RCA" },
  { id: "toil", label: "Toil & automation" },
  { id: "alerts", label: "Alerts & instrumentation" },
];

/** Where a step opens: its first stage, or the ingest page for Ingest. */
function stepRoute(step: Step, projectId: string): Route {
  const first = step.stages[0];
  return first ? { projectId, stage: first } : { projectId, stage: null, view: "ingest" };
}

function isOn(step: Step, route: Route): boolean {
  if (step.id === "ingest") return route.view === "ingest";
  return route.stage !== null && step.stages.includes(route.stage);
}

export function WorkbenchNav({
  route,
  stages,
  navigate,
  gates,
}: {
  route: Route;
  stages: Load<StageState[]>;
  navigate: (r: Route) => void;
  /** The server's gates (S13.2), which correct the state of steps judged from records. */
  gates?: GateView[];
}) {
  const byStage = new Map<Stage, StageState>(stages.state === "ready" ? stages.value.map((s) => [s.stage, s]) : []);
  const projectId = route.projectId;

  const link = (to: Route, current: "page" | "step" | undefined, children: ReactNode, className?: string) => {
    if (!projectId) return <span className={`nav-item nav-off ${className ?? ""}`}>{children}</span>;
    return (
      <a
        className={`nav-item ${className ?? ""}`}
        href={routePath(to)}
        aria-current={current}
        onClick={(e) => {
          e.preventDefault();
          navigate(to);
        }}
      >
        {children}
      </a>
    );
  };

  const onOverview = !!projectId && !route.stage && !route.settings && !route.view;
  const current = route.stage ? stepOf(route.stage) : undefined;

  return (
    <nav aria-label="Workbench" className="nav">
      <ul className="nav-group">
        <li>
          {link({ projectId, stage: null }, onOverview ? "page" : undefined, (
            <>
              <Icon name="overview" />
              <span className="nav-name">Overview</span>
            </>
          ))}
        </li>
      </ul>

      <div role="group" aria-labelledby="nav-design" className="nav-group">
        <span id="nav-design" className="eyebrow">
          Design reliability
        </span>
        <ul>
          {STEPS.map((step) => {
            const state = projectId
              ? shownState(
                  step,
                  step.stateFrom.map((s) => byStage.get(s)?.status),
                  gates?.find((g) => g.step === step.id),
                )
              : null;
            const on = isOn(step, route);
            const exact = step.id === "ingest" || (route.stage !== null && step.stages[0] === route.stage && step.stages.length === 1);
            return (
              <li key={step.id}>
                {link(
                  projectId ? stepRoute(step, projectId) : { projectId, stage: null },
                  on ? (exact ? "page" : "step") : undefined,
                  <>
                    <Icon name={step.id} />
                    <span className="nav-text">
                      <span className="nav-name">{step.label}</span>
                      {state ? (
                        <span className="nav-state" data-state={state}>
                          {STEP_STATE_TEXT[state]}
                        </span>
                      ) : (
                        projectId &&
                        stages.state !== "loading" && <span className="nav-state nav-unknown">Status unavailable</span>
                      )}
                    </span>
                    {step.gate !== null && <span className="gate" aria-label={`gate ${step.gate}`}>G{step.gate}</span>}
                  </>,
                  on ? "on" : undefined,
                )}
                {projectId && on && current === step && step.stages.length > 1 && (
                  <ul className="nav-sub" aria-label={`${step.label} stages`}>
                    {step.stages.map((stage) => {
                      const status = byStage.get(stage)?.status;
                      return (
                        <li key={stage}>
                          {link(
                            { projectId, stage },
                            route.stage === stage ? "page" : undefined,
                            <span className="nav-text">
                              <span className="nav-name">{STAGE_LABELS[stage]}</span>
                              <span className="nav-state" data-status={status ?? "unknown"}>
                                {status ? STATUS_LABELS[status] : ""}
                              </span>
                            </span>,
                          )}
                        </li>
                      );
                    })}
                  </ul>
                )}
              </li>
            );
          })}
        </ul>
      </div>

      <ul className="nav-group">
        <li>
          {link({ projectId, stage: "dashboard" }, route.stage === "dashboard" ? "page" : undefined, (
            <>
              <Icon name="dashboard" />
              <span className="nav-name">Dashboard</span>
            </>
          ))}
        </li>
        <li>
          {/* Settings work without a project too (keys are for everyone). */}
          <a
            className="nav-item"
            href={routePath({ projectId, stage: null, settings: true })}
            aria-current={route.settings ? "page" : undefined}
            onClick={(e) => {
              e.preventDefault();
              navigate({ projectId, stage: null, settings: true });
            }}
          >
            <Icon name="settings" />
            <span className="nav-name">Settings</span>
          </a>
        </li>
      </ul>

      <div role="group" aria-labelledby="nav-operate" className="nav-group">
        <span id="nav-operate" className="eyebrow">
          Operate
        </span>
        <ul>
          {OPERATE.map((o) => (
            <li key={o.id} className="nav-item nav-soon">
              <Icon name={o.id} />
              <span className="nav-text">
                <span className="nav-name">{o.label}</span>
                <span className="soon">Not yet available</span>
              </span>
            </li>
          ))}
        </ul>
      </div>
    </nav>
  );
}
