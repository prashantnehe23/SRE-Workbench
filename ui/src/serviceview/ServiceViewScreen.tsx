import { useEffect, useMemo, useRef, useState } from "react";
import type { ApiClient } from "../api/client";
import type { ApiError, CriticalityLabel, ServiceCriticality, ServiceViewData, StageStatus } from "../api/types";
import { Computed, FactBadges, factFrame } from "../trust/Trust";
import { asApiError, ok, useLoad } from "../load";
import { drawGraph } from "../topology/graph";
import { Approve } from "../stages/Approve";
import { INPUT_TEXT, labelLine, LABEL_TEXT, score, toElements } from "./model";

function Problem({ error }: { error: ApiError }) {
  return (
    <p role="alert" className="problem">
      <strong>{error.code}</strong>: {error.message}
    </p>
  );
}

function Inputs({ s }: { s: ServiceCriticality }) {
  return (
    <details>
      <summary>Why {score(s.score)}</summary>
      <dl>
        {(Object.keys(INPUT_TEXT) as (keyof typeof INPUT_TEXT)[]).map((k) => (
          <div key={k}>
            <dt>
              {INPUT_TEXT[k]}: {score(s.inputs[k].value)}
            </dt>
            <dd>
              {s.inputs[k].basis}
              {s.inputs[k].evidence.length > 0 && <span className="muted"> (evidence: {s.inputs[k].evidence.join(", ")})</span>}
            </dd>
          </div>
        ))}
      </dl>
    </details>
  );
}

function OverrideForm({
  api,
  projectId,
  s,
  onDone,
}: {
  api: ApiClient;
  projectId: string;
  s: ServiceCriticality;
  onDone: () => void;
}) {
  const [open, setOpen] = useState(false);
  const [label, setLabel] = useState<CriticalityLabel>(s.label === "critical" ? "not_critical" : "critical");
  const [reason, setReason] = useState("");
  const [actor, setActor] = useState("");
  const [error, setError] = useState<ApiError | null>(null);
  const name = s.service.name;
  const save = async () => {
    setError(null);
    try {
      await ok(
        api.PUT("/api/projects/{projectId}/service-view/{serviceId}/override", {
          params: { path: { projectId, serviceId: name } },
          body: { label, reason, actor },
        }),
      );
      setOpen(false);
      onDone();
    } catch (e) {
      setError(asApiError(e, "The override could not be saved."));
    }
  };
  if (!open)
    return (
      <button type="button" onClick={() => setOpen(true)}>
        Override {name}
      </button>
    );
  return (
    <form
      aria-label={`Override ${name}`}
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <label>
        Label
        <select value={label} onChange={(e) => setLabel(e.target.value as CriticalityLabel)}>
          {(Object.keys(LABEL_TEXT) as CriticalityLabel[]).map((l) => (
            <option key={l} value={l}>
              {LABEL_TEXT[l]}
            </option>
          ))}
        </select>
      </label>
      <label>
        Reason
        <input value={reason} onChange={(e) => setReason(e.target.value)} />
      </label>
      <label>
        Your name
        <input value={actor} onChange={(e) => setActor(e.target.value)} />
      </label>
      <button type="submit" disabled={!reason.trim() || !actor.trim()}>
        Save override
      </button>
      <button type="button" onClick={() => setOpen(false)}>
        Cancel
      </button>
      {error && <Problem error={error} />}
    </form>
  );
}

function Loaded({
  api,
  projectId,
  view,
  stageStatus,
  onChanged,
}: {
  api: ApiClient;
  projectId: string;
  view: ServiceViewData;
  stageStatus: StageStatus | undefined;
  onChanged: () => void;
}) {
  const elements = useMemo(() => toElements(view), [view]);
  const container = useRef<HTMLDivElement | null>(null);
  const [drawError, setDrawError] = useState<string | null>(null);
  const [runError, setRunError] = useState<ApiError | null>(null);
  useEffect(() => {
    const el = container.current;
    if (!el || elements.length === 0) return;
    try {
      const handle = drawGraph(el, elements, () => undefined);
      setDrawError(null);
      return () => handle.destroy();
    } catch (error) {
      setDrawError(error instanceof Error ? error.message : "The graph could not be drawn.");
    }
  }, [elements]);

  const canEdit = stageStatus === "awaiting_approval";
  const run = async () => {
    setRunError(null);
    try {
      await ok(
        api.POST("/api/projects/{projectId}/stages/{stage}/start", {
          params: { path: { projectId, stage: "service_view" } },
        }),
      );
      onChanged();
    } catch (e) {
      setRunError(asApiError(e, "The stage could not be started."));
    }
  };
  return (
    <>
      <p>
        Entry point <code>{view.entry_point}</code>, {view.traces} journey traces, {view.services.length} services.
        {view.excluded.length > 0 && <> Left out by configuration: {view.excluded.join(", ")}.</>}
      </p>
      {view.unreadable_services.length > 0 && (
        <p role="note" className="notice">
          Seen in the traces but not yet verified or approved, so not shown: {view.unreadable_services.join(", ")}.
        </p>
      )}
      <h3>Journey steps</h3>
      {view.steps.length === 0 ? (
        <p className="muted">No steps.</p>
      ) : (
        <ol aria-label="Journey steps" className="steps-strip">
          {view.steps.map((s) => (
            <li key={s.id} {...factFrame(s.envelope.status, s.id)}>
              <span className="step-name">{s.name}</span>
              <FactBadges envelope={s.envelope} />
            </li>
          ))}
        </ol>
      )}
      <p className="legend">
        Bigger node: higher criticality score. Orange with <em>(critical)</em>: labelled critical. Double border: a person
        overrode the label. Dashed line: asynchronous call. The score is computed from four inputs, not by a model.
      </p>
      <div
        ref={container}
        className="topology-graph"
        role="img"
        aria-label={`Service graph: ${view.services.length} services, sized by criticality score. The table below shows the same facts.`}
      />
      {drawError && (
        <p role="alert" className="problem">
          The graph could not be drawn here ({drawError}). The table below shows the same facts.
        </p>
      )}
      <h3>Ranking</h3>
      <div className="table-wrap" tabIndex={0}>
      <table aria-label="Criticality ranking">
        <thead>
          <tr>
            <th>Service</th>
            <th>Score</th>
            <th>Label</th>
            <th>Detail</th>
            {canEdit && <th>Override</th>}
          </tr>
        </thead>
        <tbody>
          {view.services.map((s) => (
            <tr key={s.service.id} {...factFrame(s.service.body.envelope.status, s.service.id)}>
              <td>
                {s.service.name}
                <FactBadges envelope={s.service.body.envelope} />
              </td>
              <td className="computed-cell">
                <Computed label="criticality score">{score(s.score)}</Computed>
              </td>
              <td>
                {labelLine(s)}
                {s.label_override && (
                  <span {...factFrame(s.label_override.envelope.status, s.label_override.id)}>
                    {" "}override <FactBadges envelope={s.label_override.envelope} />
                  </span>
                )}
              </td>
              <td>
                <Inputs s={s} />
              </td>
              {canEdit && (
                <td>
                  <OverrideForm api={api} projectId={projectId} s={s} onDone={onChanged} />
                </td>
              )}
            </tr>
          ))}
        </tbody>
      </table>
      </div>
      {stageStatus === "pending" || stageStatus === "failed" ? (
        <p>
          <button type="button" onClick={() => void run()}>
            Run the service view
          </button>{" "}
          <span className="muted">Needs the code stage approved. Then you can override labels and approve.</span>
          {runError && <Problem error={runError} />}
        </p>
      ) : stageStatus === "approved" ? (
        <p className="muted">Approved. The labels are fixed.</p>
      ) : stageStatus === "awaiting_approval" ? (
        <Approve
          api={api}
          projectId={projectId}
          stage="service_view"
          label="service view"
          consequence="Approving makes this ranking, with your overrides, what the next stage works from."
          onDone={onChanged}
        />
      ) : null}
    </>
  );
}

export function ServiceViewScreen({
  api,
  projectId,
  stageStatus,
  onChanged,
}: {
  api: ApiClient;
  projectId: string;
  stageStatus: StageStatus | undefined;
  onChanged: () => void;
}) {
  const [version, setVersion] = useState(0);
  const loaded = useLoad<ServiceViewData>(`service-view:${projectId}:${version}`, () =>
    ok(api.GET("/api/projects/{projectId}/service-view", { params: { path: { projectId } } })),
  );
  return (
    <section aria-label="Service view">
      <h2>Service view</h2>
      {loaded.state === "loading" && <p>Loading the service view…</p>}
      {loaded.state === "error" && (
        <>
          <Problem error={loaded.error} />
          {loaded.error.code === "not_found" && <p>Describe the journey first: the service view starts from its entry point.</p>}
        </>
      )}
      {loaded.state === "ready" && (
        <Loaded
          api={api}
          projectId={projectId}
          view={loaded.value}
          stageStatus={stageStatus}
          onChanged={() => {
            setVersion((v) => v + 1);
            onChanged();
          }}
        />
      )}
    </section>
  );
}
