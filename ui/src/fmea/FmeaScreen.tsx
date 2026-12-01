import { useEffect, useState } from "react";
import type { ApiClient } from "../api/client";
import type { ApiError, Fmea, FmeaRow, StageStatus } from "../api/types";
import { Computed, FactBadges, factFrame } from "../trust/Trust";
import { asApiError, ok, useLoad } from "../load";
import { BAND_TEXT, componentName, type Direction, firstDirection, SOURCE_TEXT, type SortKey, sortRows } from "./model";
import { ServiceMap } from "../map/ServiceMap";
import { Detail, Matrix, band } from "./Matrix";

function Problem({ error }: { error: ApiError }) {
  return (
    <p role="alert" className="problem">
      <strong>{error.code}</strong>: {error.message}
    </p>
  );
}

const COLUMNS: { key: SortKey | null; label: string }[] = [
  { key: "component", label: "Component" },
  { key: "name", label: "Failure mode" },
  { key: null, label: "Effect" },
  { key: "severity", label: "S" },
  { key: "occurrence", label: "O" },
  { key: "detection", label: "D" },
  { key: "rpn", label: "RPN" },
  { key: "priority", label: "Priority" },
  { key: "tenet", label: "Tenet" },
  { key: null, label: "Evidence" },
];

function Edit({
  api,
  projectId,
  row,
  onDone,
}: {
  api: ApiClient;
  projectId: string;
  row: FmeaRow;
  onDone: () => void;
}) {
  const [open, setOpen] = useState(false);
  const [s, setS] = useState(String(row.severity));
  const [o, setO] = useState(String(row.occurrence));
  const [d, setD] = useState(String(row.detection));
  const [actor, setActor] = useState("");
  const [why, setWhy] = useState("");
  const [error, setError] = useState<ApiError | null>(null);
  const name = row.failure_mode.name;
  // The server decides what needs a reason; the form asks for one when a severity 9 or 10 is being lowered.
  const lowering = row.watchlist && Number(s) < 9;
  const save = async () => {
    setError(null);
    try {
      await ok(
        api.PATCH("/api/projects/{projectId}/fmea/{failureModeId}", {
          params: { path: { projectId, failureModeId: row.failure_mode.id } },
          body: {
            actor,
            severity: Number(s),
            occurrence: Number(o),
            detection: Number(d),
            ...(lowering ? { justification: why } : {}),
          },
        }),
      );
      setOpen(false);
      onDone();
    } catch (e) {
      setError(asApiError(e, "The scores could not be saved."));
    }
  };
  if (!open)
    return (
      <button type="button" onClick={() => setOpen(true)}>
        Edit scores of {name} ({componentName(row.component_id)})
      </button>
    );
  const field = (label: string, v: string, set: (x: string) => void) => (
    <label>
      {label}
      <input type="number" min={1} max={10} step={1} value={v} onChange={(e) => set(e.target.value)} />
    </label>
  );
  return (
    <form
      aria-label={`Edit scores of ${name} (${componentName(row.component_id)})`}
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      {field("Severity", s, setS)}
      {field("Occurrence", o, setO)}
      {field("Detection", d, setD)}
      {lowering && (
        <label>
          Why is the severity lower? (required: this failure mode is on the catastrophic watchlist)
          <textarea rows={2} value={why} onChange={(e) => setWhy(e.target.value)} />
        </label>
      )}
      <label>
        Your name
        <input value={actor} onChange={(e) => setActor(e.target.value)} />
      </label>
      <p className="muted">1 is best and 10 is worst on each scale. You may score below a rule's minimum; the edit is recorded under your name.</p>
      <button type="submit" disabled={!actor.trim() || (lowering && !why.trim())}>
        Save scores
      </button>
      <button type="button" onClick={() => setOpen(false)}>
        Cancel
      </button>
      {error && <Problem error={error} />}
    </form>
  );
}

function Score({ value, source }: { value: number; source: "rule" | "model" | "human" }) {
  return (
    <>
      {value} <span className="muted">({SOURCE_TEXT[source]})</span>
    </>
  );
}

/** The run control. The start call returns only when the stage has finished, so while it is out the
 *  panel says it is running and for how long; afterwards it says what came of it. */
function RunPanel({
  api,
  projectId,
  stageStatus,
  rowCount,
  onChanged,
}: {
  api: ApiClient;
  projectId: string;
  stageStatus: StageStatus | undefined;
  rowCount: number;
  onChanged: () => void;
}) {
  const [running, setRunning] = useState(false);
  const [seconds, setSeconds] = useState(0);
  const [error, setError] = useState<ApiError | null>(null);
  const [finished, setFinished] = useState(false);
  useEffect(() => {
    if (!running) return;
    const t = window.setInterval(() => setSeconds((n) => n + 1), 1000);
    return () => window.clearInterval(t);
  }, [running]);
  const run = async () => {
    setError(null);
    setFinished(false);
    setSeconds(0);
    setRunning(true);
    try {
      await ok(
        api.POST("/api/projects/{projectId}/stages/{stage}/start", { params: { path: { projectId, stage: "fmea" } } }),
      );
      setFinished(true);
    } catch (e) {
      setError(asApiError(e, "The stage could not be started."));
    } finally {
      setRunning(false);
      onChanged();
    }
  };
  const canRun = stageStatus === "pending" || stageStatus === "failed";
  if (!canRun && !running && !error && !finished) return null;
  const title = running
    ? "Running the FMEA…"
    : error
      ? "The FMEA did not finish"
      : finished
        ? "The FMEA has finished"
        : stageStatus === "failed"
          ? "The last FMEA run failed"
          : "The FMEA has not run yet";
  const detail = running
    ? `Working for ${seconds} s. The rules score what the code and traces show, then the model is asked once per critical component. Leave this page open.`
    : error
      ? "Fix the cause below and run it again."
      : finished
        ? `${rowCount} failure mode${rowCount === 1 ? "" : "s"} proposed. Review them, then approve with the gate card below.`
        : "Needs the service view approved and a model configured.";
  return (
    <section aria-label="Run the FMEA" className="panel run-panel" data-running={running}>
      <div className="run-head">
        {running ? (
          <span className="spinner" aria-hidden="true" />
        ) : (
          <span className="step-dot" data-state={error ? "bad" : finished ? "ok" : "idle"} aria-hidden="true" />
        )}
        <div className="grow">
          <strong>{title}</strong>
          <div className="muted" role="status" aria-live="polite">
            {detail}
          </div>
        </div>
        {canRun && (
          <button type="button" className="btn primary" disabled={running} onClick={() => void run()}>
            {running ? "Running…" : stageStatus === "failed" ? "Run the FMEA again" : "Run the FMEA"}
          </button>
        )}
      </div>
      {running && <div className="indeterminate" aria-hidden="true" />}
      {error && <Problem error={error} />}
    </section>
  );
}

function Loaded({
  api,
  projectId,
  fmea,
  stageStatus,
  onChanged,
}: {
  api: ApiClient;
  projectId: string;
  fmea: Fmea;
  stageStatus: StageStatus | undefined;
  onChanged: () => void;
}) {
  const [sort, setSort] = useState<{ key: SortKey; direction: Direction }>({ key: "rpn", direction: "desc" });
  // The filter is by the priority band the server serves; the UI does not classify (R3).
  const [only, setOnly] = useState<"all" | "urgent">("all");
  const urgent = fmea.rows.filter((r) => r.priority.band !== "medium");
  const critical = fmea.rows.filter((r) => r.priority.band === "critical").length;
  const high = fmea.rows.filter((r) => r.priority.band === "high").length;
  const [cell, setCell] = useState<[number, number] | null>(null);
  const [open, setOpen] = useState<string | null>(null);
  const shown = (only === "urgent" ? urgent : fmea.rows).filter(
    (r) => cell === null || (band(r.severity) === cell[0] && band(r.occurrence) === cell[1]),
  );
  const rows = sortRows(shown, sort.key, sort.direction);
  const canEdit = stageStatus === "awaiting_approval";
  const selected = fmea.rows.find((r) => r.failure_mode.id === open) ?? rows[0];
  const header = (key: SortKey) =>
    setSort((s) => (s.key === key ? { key, direction: s.direction === "asc" ? "desc" : "asc" } : { key, direction: firstDirection(key) }));
  return (
    <>
      <RunPanel api={api} projectId={projectId} stageStatus={stageStatus} rowCount={fmea.rows.length} onChanged={onChanged} />
      {stageStatus === "approved" && fmea.rows.length === 0 && (
        <p role="alert" className="problem">
          <strong>No failure modes.</strong> This stage was approved with nothing in it, so the SLI stage has nothing to cover. Check
          that the journey's entry point matches the traces (the service view should show traces), then run the FMEA again.
        </p>
      )}
      <div className="tiles">
        <div className="tile">
          <span className="eyebrow">Critical</span>
          <span className="big num" data-level="crit">
            {critical}
          </span>
          <span className="muted">Severity 9–10 or RPN above 400</span>
        </div>
        <div className="tile">
          <span className="eyebrow">High</span>
          <span className="big num" data-level="high">
            {high}
          </span>
          <span className="muted">RPN above 200</span>
        </div>
        <div className="tile">
          <span className="eyebrow">All failure modes</span>
          <span className="big num">{fmea.rows.length}</span>
          <span className="muted">{fmea.rows.filter((r) => r.watchlist).length} on the catastrophic watchlist</span>
        </div>
      </div>
      <p className="legend">
        S is severity, O occurrence and D detection, each from 1 to 10 with 10 the worst. RPN is S × O × D, computed by the server.
        Beside each score in the table: who set it — a <em>rule</em> from evidence, the <em>model</em> with a rationale, or <em>you</em>.
      </p>
      {fmea.rows.length === 0 ? (
        <p>No failure modes yet. They appear once the FMEA stage has run.</p>
      ) : (
        <>
          <div className="fm-split">
            <section aria-label="Failure mode list" className="panel">
              <div className="panel-h">
                <h3>Failure modes</h3>
                <div className="seg" role="group" aria-label="Show">
                  <button type="button" aria-pressed={only === "urgent"} onClick={() => setOnly("urgent")}>
                    Critical + high ({urgent.length})
                  </button>
                  <button type="button" aria-pressed={only === "all"} onClick={() => setOnly("all")}>
                    All ({fmea.rows.length})
                  </button>
                </div>
              </div>
              <Matrix rows={fmea.rows} cell={cell} onCell={setCell} />
              <ul className="fm-rows" aria-label="Failure modes">
                {rows.length === 0 && <li className="faint">No failure modes in this selection.</li>}
                {rows.map((r) => (
                  <li key={r.failure_mode.id}>
                    <button
                      type="button"
                      className="fm-row"
                      aria-pressed={selected?.failure_mode.id === r.failure_mode.id}
                      aria-label={`Details of ${r.failure_mode.name}`}
                      onClick={() => setOpen(r.failure_mode.id)}
                    >
                      <span className="sev" data-band={r.priority.band} aria-hidden="true" />
                      <span className="grow">
                        <span className="fm-name">{r.failure_mode.name}</span>
                        <span className="faint mono">
                          {componentName(r.component_id)} · S{r.severity} O{r.occurrence} D{r.detection} · RPN {r.rpn}
                        </span>
                      </span>
                      <span className="tag" data-band={r.priority.band}>
                        {BAND_TEXT[r.priority.band]}
                      </span>
                    </button>
                  </li>
                ))}
              </ul>
            </section>
            <div>
              <Detail row={selected} />
              {selected && canEdit && (
                <div className="panel">
                  <Edit api={api} projectId={projectId} row={selected} onDone={onChanged} />
                </div>
              )}
            </div>
          </div>
          {fmea.rows.some((r) => r.watchlist) && (
            <section aria-label="Catastrophic watchlist" className="panel">
              <h3>Catastrophic watchlist</h3>
              <p className="muted">
                Severity 9 or 10. These stay at High or above however low the RPN is, and lowering one below 9 needs a written reason.
              </p>
              <ul>
                {fmea.rows
                  .filter((r) => r.watchlist)
                  .map((r) => (
                    <li key={r.failure_mode.id}>
                      {componentName(r.component_id)}: {r.failure_mode.name} (severity {r.severity}, RPN {r.rpn}, {BAND_TEXT[r.priority.band]})
                    </li>
                  ))}
              </ul>
            </section>
          )}
          <details className="panel fm-table">
            <summary>All scores as a sortable table</summary>
            <div className="table-wrap" tabIndex={0}>
              <table aria-label="Failure mode scores">
                <thead>
                  <tr>
                    {COLUMNS.map((c) => (
                      <th
                        key={c.label}
                        scope="col"
                        aria-sort={c.key && sort.key === c.key ? (sort.direction === "asc" ? "ascending" : "descending") : undefined}
                      >
                        {c.key ? (
                          <button type="button" onClick={() => header(c.key as SortKey)}>
                            {c.label}
                          </button>
                        ) : (
                          c.label
                        )}
                      </th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {rows.map((r) => (
                    <tr key={r.failure_mode.id} {...factFrame(r.failure_mode.body.envelope.status, r.failure_mode.id)}>
                      <td>{componentName(r.component_id)}</td>
                      <td>
                        {r.failure_mode.name}
                        <br />
                        <FactBadges envelope={r.failure_mode.body.envelope} />
                      </td>
                      <td>{r.effect}</td>
                      <td>
                        <Score value={r.severity} source={r.score_sources.severity} />
                      </td>
                      <td>
                        <Score value={r.occurrence} source={r.score_sources.occurrence} />
                      </td>
                      <td>
                        <Score value={r.detection} source={r.score_sources.detection} />
                      </td>
                      <td className="computed-cell">
                        <Computed>
                          <strong>{r.rpn}</strong>
                        </Computed>
                      </td>
                      <td className="computed-cell" title={r.priority.reason}>
                        <Computed>
                          <span className="tag" data-band={r.priority.band}>
                            {BAND_TEXT[r.priority.band]}
                          </span>
                        </Computed>
                      </td>
                      <td>{r.tenet}</td>
                      <td>{r.evidence.join(", ")}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </details>
        </>
      )}
      {stageStatus === "approved" ? (
        <p className="muted">Approved. The scores are fixed.</p>
      ) : stageStatus === "awaiting_approval" ? (
        <p className="muted">Approve it with the gate card below.</p>
      ) : null}
    </>
  );
}

export function FmeaScreen({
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
  const loaded = useLoad<Fmea>(`fmea:${projectId}:${version}`, () =>
    ok(api.GET("/api/projects/{projectId}/fmea", { params: { path: { projectId } } })),
  );
  return (
    <section aria-label="FMEA" className="fmea-page">
      <div className="page-head">
        <span className="eyebrow">Assess risk</span>
        <h2>Failure modes and effects</h2>
        <p className="muted">
          Scored by rules where there is evidence and by the model where there is not. Critical and high modes go forward to SLI design.
        </p>
      </div>
      {loaded.state === "loading" && <p>Loading the FMEA…</p>}
      {loaded.state === "error" && <Problem error={loaded.error} />}
      {loaded.state === "ready" && (
        <Loaded
          api={api}
          projectId={projectId}
          fmea={loaded.value}
          stageStatus={stageStatus}
          onChanged={() => {
            setVersion((v) => v + 1);
            onChanged();
          }}
        />
      )}
      <ServiceMap api={api} projectId={projectId} title="Service map" defaultOverlay="failure_modes" />
    </section>
  );
}
