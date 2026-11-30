import { useState } from "react";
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
  const [runError, setRunError] = useState<ApiError | null>(null);
  // S13.7 (partial): filter by the priority band the server serves; the UI does not classify (R3).
  // TRADEOFF: "All" stays the default for now (the backlog asks for Critical + high first).
  const [only, setOnly] = useState<"all" | "urgent">("all");
  const urgent = fmea.rows.filter((r) => r.priority.band !== "medium");
  const [cell, setCell] = useState<[number, number] | null>(null);
  const [open, setOpen] = useState<string | null>(null);
  const shown = (only === "urgent" ? urgent : fmea.rows).filter(
    (r) => cell === null || (band(r.severity) === cell[0] && band(r.occurrence) === cell[1]),
  );
  const rows = sortRows(shown, sort.key, sort.direction);
  const canEdit = stageStatus === "awaiting_approval";
  const run = async () => {
    setRunError(null);
    try {
      await ok(
        api.POST("/api/projects/{projectId}/stages/{stage}/start", { params: { path: { projectId, stage: "fmea" } } }),
      );
      onChanged();
    } catch (e) {
      setRunError(asApiError(e, "The stage could not be started."));
    }
  };
  const header = (key: SortKey) =>
    setSort((s) => (s.key === key ? { key, direction: s.direction === "asc" ? "desc" : "asc" } : { key, direction: firstDirection(key) }));
  return (
    <>
      <p className="legend">
        S is severity, O occurrence and D detection, each from 1 to 10 with 10 the worst (most severe, most likely, hardest to
        detect). RPN is S × O × D, computed by the server. The priority band follows the RPN (above 200 High, above 400 Critical) but a severity of 9 or more is never below High. Beside each score: who set it — a <em>rule</em> from evidence, the{" "}
        <em>model</em> with a rationale, or <em>you</em>.
      </p>
      {fmea.rows.some((r) => r.watchlist) && (
        <section aria-label="Catastrophic watchlist">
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
      {rows.length === 0 ? (
        <p>No failure modes yet. They appear once the FMEA stage has run.</p>
      ) : (
        <div className="table-wrap" tabIndex={0}>
        <Matrix rows={fmea.rows} cell={cell} onCell={setCell} />
        <Detail row={fmea.rows.find((r) => r.failure_mode.id === open)} />
        <div className="seg" role="group" aria-label="Show">
          <button type="button" aria-pressed={only === "urgent"} onClick={() => setOnly("urgent")}>
            Critical + high ({urgent.length})
          </button>
          <button type="button" aria-pressed={only === "all"} onClick={() => setOnly("all")}>
            All ({fmea.rows.length})
          </button>
        </div>
        <table aria-label="Failure modes">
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
              {canEdit && <th scope="col">Edit</th>}
            </tr>
          </thead>
          <tbody>
            {rows.map((r) => {
              const env = r.failure_mode.body.envelope;
              return (
                <tr key={r.failure_mode.id} {...factFrame(env.status, r.failure_mode.id)}>
                  <td>{componentName(r.component_id)}</td>
                  <td>
                    {r.failure_mode.name}{" "}
                    <button type="button" className="link" onClick={() => setOpen(r.failure_mode.id)} aria-label={`Details of ${r.failure_mode.name}`}>
                      Details
                    </button>
                    <br />
                    <FactBadges envelope={env} />
                    {r.rationale && (
                      <details>
                        <summary>Why these scores</summary>
                        <p>{r.rationale}</p>
                        <p className="muted">Cause: {r.cause}</p>
                      </details>
                    )}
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
                  <td title={r.priority.reason} className="computed-cell">
                    <Computed>
                      <span className="tag" data-band={r.priority.band}>
                        {BAND_TEXT[r.priority.band]}
                      </span>
                    </Computed>
                    <br />
                    <span className="muted">{r.priority.reason}</span>
                  </td>
                  <td>{r.tenet}</td>
                  <td>{r.evidence.join(", ")}</td>
                  {canEdit && (
                    <td>
                      <Edit api={api} projectId={projectId} row={r} onDone={onChanged} />
                    </td>
                  )}
                </tr>
              );
            })}
          </tbody>
        </table>
        </div>
      )}
      {stageStatus === "pending" || stageStatus === "failed" ? (
        <p>
          <button type="button" onClick={() => void run()}>
            Run the FMEA
          </button>{" "}
          <span className="muted">Needs the service view approved and a model configured. It asks the model once per critical component.</span>
          {runError && <Problem error={runError} />}
        </p>
      ) : stageStatus === "approved" ? (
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
    <section aria-label="FMEA">
      <h2>Failure modes and effects</h2>
      <ServiceMap api={api} projectId={projectId} title="Service map" defaultOverlay="failure_modes" />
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
    </section>
  );
}
