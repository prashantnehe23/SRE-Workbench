import { useEffect, useMemo, useRef, useState } from "react";
import type { ApiClient } from "../api/client";
import type { ApiError, SliList, SliView, StageStatus } from "../api/types";
import { percent, SOURCE_LABELS, statusLabel } from "../components/model";
import { asApiError, ok, useLoad } from "../load";
import { drawGraph } from "../topology/graph";
import { Approve } from "../stages/Approve";
import {
  definition,
  events,
  position,
  positionElements,
  SCOPE_TEXT,
  shortId,
} from "./model";

function Problem({ error }: { error: ApiError }) {
  return (
    <p role="alert" className="problem">
      <strong>{error.code}</strong>: {error.message}
    </p>
  );
}

/** The card's place on the topology: callers, the measured component, then what it calls. The
 *  sentence stays as the text version, and as the whole answer if the drawing cannot be made. */
function Position({ v }: { v: SliView }) {
  const elements = useMemo(() => positionElements(v), [v]);
  const container = useRef<HTMLDivElement | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    const el = container.current;
    if (!el || elements.length === 0) return;
    try {
      const handle = drawGraph(el, elements, () => undefined);
      setFailed(false);
      return () => handle.destroy();
    } catch {
      setFailed(true);
    }
  }, [elements]);
  return (
    <div>
      <p>{position(v)}</p>
      {elements.length > 0 && (
        <div
          ref={container}
          role="img"
          aria-label={`Where ${v.sli.name} is measured`}
          className="sli-position"
          hidden={failed}
          style={{ height: 160 }}
        />
      )}
    </div>
  );
}

function Instrumentation({ v }: { v: SliView }) {
  const i = v.instrumentation;
  return (
    <div>
      <h4>Telemetry</h4>
      {i.existing ? (
        <p>
          Can be computed from spans already in the store:{" "}
          {i.existing_spans.map((s) => `“${s}”`).join(", ")}.
        </p>
      ) : (
        <p>
          Cannot be computed yet.
          {i.existing_spans.length > 0 && (
            <>
              {" "}
              Spans that exist:{" "}
              {i.existing_spans.map((s) => `“${s}”`).join(", ")}.
            </>
          )}
        </p>
      )}
      {i.to_add.length > 0 && (
        <ul aria-label="To add">
          {i.to_add.map((a) => (
            <li key={`${a.kind}:${a.name}`}>
              Add {a.kind} <code>{a.name}</code> at {a.where}.{" "}
              <span className="muted">{a.note}</span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function Edit({
  api,
  projectId,
  v,
  onDone,
}: {
  api: ApiClient;
  projectId: string;
  v: SliView;
  onDone: () => void;
}) {
  const [open, setOpen] = useState(false);
  const s = v.sli;
  const [name, setName] = useState(s.name);
  const [valid, setValid] = useState(s.valid.description);
  const [good, setGood] = useState(s.good.description);
  const [value, setValue] = useState(
    s.threshold ? String(s.threshold.value) : "",
  );
  const [unit, setUnit] = useState(s.threshold ? s.threshold.unit : "ms");
  const [actor, setActor] = useState("");
  const [error, setError] = useState<ApiError | null>(null);
  const save = async () => {
    setError(null);
    try {
      await ok(
        api.PATCH("/api/projects/{projectId}/slis/{sliId}", {
          params: { path: { projectId, sliId: s.id } },
          body: {
            actor,
            name,
            valid: { ...s.valid, description: valid },
            good: { ...s.good, description: good },
            ...(s.threshold
              ? { threshold: { value: Number(value), unit } }
              : {}),
          },
        }),
      );
      setOpen(false);
      onDone();
    } catch (e) {
      setError(asApiError(e, "The SLI could not be saved."));
    }
  };
  if (!open)
    return (
      <button type="button" onClick={() => setOpen(true)}>
        Edit {s.name}
      </button>
    );
  return (
    <form
      aria-label={`Edit ${s.name}`}
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <label>
        Name
        <input value={name} onChange={(e) => setName(e.target.value)} />
      </label>
      <label>
        Valid events (what is counted)
        <input value={valid} onChange={(e) => setValid(e.target.value)} />
      </label>
      <label>
        Good events (which of them are good)
        <input value={good} onChange={(e) => setGood(e.target.value)} />
      </label>
      {s.threshold && (
        <>
          <label>
            Threshold
            <input
              type="number"
              value={value}
              onChange={(e) => setValue(e.target.value)}
            />
          </label>
          <label>
            Unit
            <input value={unit} onChange={(e) => setUnit(e.target.value)} />
          </label>
        </>
      )}
      <label>
        Your name
        <input value={actor} onChange={(e) => setActor(e.target.value)} />
      </label>
      <p className="muted">
        It must stay a share of good events among valid events. A latency SLI's
        good events follow its threshold.
      </p>
      <button type="submit" disabled={!actor.trim() || !name.trim()}>
        Save {s.name}
      </button>
      <button type="button" onClick={() => setOpen(false)}>
        Cancel
      </button>
      {error && <Problem error={error} />}
    </form>
  );
}

function Drop({
  api,
  projectId,
  v,
  onDone,
}: {
  api: ApiClient;
  projectId: string;
  v: SliView;
  onDone: () => void;
}) {
  const [open, setOpen] = useState(false);
  const [actor, setActor] = useState("");
  const [reason, setReason] = useState("");
  const [error, setError] = useState<ApiError | null>(null);
  const drop = async () => {
    setError(null);
    try {
      await ok(
        api.PATCH("/api/projects/{projectId}/slis/{sliId}", {
          params: { path: { projectId, sliId: v.sli.id } },
          body: { actor, dropped: true, reason },
        }),
      );
      onDone();
    } catch (e) {
      setError(asApiError(e, "The SLI could not be dropped."));
    }
  };
  if (!open)
    return (
      <button type="button" onClick={() => setOpen(true)}>
        Drop {v.sli.name}
      </button>
    );
  return (
    <form
      aria-label={`Drop ${v.sli.name}`}
      onSubmit={(e) => {
        e.preventDefault();
        void drop();
      }}
    >
      <p>
        Drop “{v.sli.name}”? It will not be committed to, and it is removed from
        what the stage approves.
      </p>
      <label>
        Your name
        <input value={actor} onChange={(e) => setActor(e.target.value)} />
      </label>
      <label>
        Why it is being dropped
        <textarea value={reason} onChange={(e) => setReason(e.target.value)} />
      </label>
      <button
        type="submit"
        disabled={!actor.trim() || reason.trim().length < 15}
      >
        Confirm drop of {v.sli.name}
      </button>
      <button type="button" onClick={() => setOpen(false)}>
        Keep it
      </button>
      {error && <Problem error={error} />}
    </form>
  );
}

function Card({
  api,
  projectId,
  v,
  canEdit,
  onChanged,
}: {
  api: ApiClient;
  projectId: string;
  v: SliView;
  canEdit: boolean;
  onChanged: () => void;
}) {
  const env = v.sli.envelope;
  return (
    <article aria-label={v.sli.name} className="sli-card">
      <h3>{v.sli.name}</h3>
      <p>
        <span className="tag">{SCOPE_TEXT[v.sli.scope]}</span>
        <span className="tag">{v.sli.tenet}</span>
        <span className="tag">source: {SOURCE_LABELS[env.source]}</span>
        <span className="tag">confidence {percent(env.confidence)}</span>
        <span className="tag" data-status={env.status}>
          {statusLabel(env.status)}
        </span>
      </p>
      <p>{definition(v)}</p>
      <p className="muted">Counted: {events(v)}.</p>
      <Position v={v} />
      <p>
        Would reveal:{" "}
        {v.failure_modes.length > 0
          ? v.failure_modes.map(shortId).join("; ")
          : "no failure mode linked"}
        .
      </p>
      <Instrumentation v={v} />
      {canEdit && (
        <p>
          <Edit api={api} projectId={projectId} v={v} onDone={onChanged} />{" "}
          <Drop api={api} projectId={projectId} v={v} onDone={onChanged} />
        </p>
      )}
    </article>
  );
}

export function SliScreen({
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
  const [runError, setRunError] = useState<ApiError | null>(null);
  const loaded = useLoad<SliList>(`slis:${projectId}:${version}`, () =>
    ok(
      api.GET("/api/projects/{projectId}/slis", {
        params: { path: { projectId } },
      }),
    ),
  );
  const changed = () => {
    setVersion((n) => n + 1);
    onChanged();
  };
  const run = async () => {
    setRunError(null);
    try {
      await ok(
        api.POST("/api/projects/{projectId}/stages/{stage}/start", {
          params: { path: { projectId, stage: "sli" } },
        }),
      );
      changed();
    } catch (e) {
      setRunError(asApiError(e, "The stage could not be started."));
    }
  };
  const canEdit = stageStatus === "awaiting_approval";
  return (
    <section aria-label="SLIs">
      <h2>Service level indicators</h2>
      <p className="legend">
        Each SLI is the share of valid events that are good, never a percentile.
        Boundary SLIs measure where the user meets the system and come first;
        component SLIs follow, at most three. Only the SLIs left when the stage
        is approved are committed to.
      </p>
      {loaded.state === "loading" && <p>Loading the SLIs…</p>}
      {loaded.state === "error" && <Problem error={loaded.error} />}
      {loaded.state === "ready" && loaded.value.slis.length === 0 && (
        <p>No SLIs yet. They appear once the SLI stage has run.</p>
      )}
      {loaded.state === "ready" &&
        loaded.value.slis.map((v) => (
          <Card
            key={v.sli.id}
            api={api}
            projectId={projectId}
            v={v}
            canEdit={canEdit}
            onChanged={changed}
          />
        ))}
      {stageStatus === "pending" || stageStatus === "failed" ? (
        <p>
          <button type="button" onClick={() => void run()}>
            Propose SLIs
          </button>{" "}
          <span className="muted">
            Needs the FMEA approved and a model configured.
          </span>
          {runError && <Problem error={runError} />}
        </p>
      ) : stageStatus === "approved" ? (
        <p className="muted">
          Approved. These are the SLIs the team commits to.
        </p>
      ) : stageStatus === "awaiting_approval" ? (
        <Approve
          api={api}
          projectId={projectId}
          stage="sli"
          label="SLIs"
          consequence="Approving commits the team to the SLIs that remain; only approved SLIs go on to the baseline."
          onDone={changed}
        />
      ) : null}
    </section>
  );
}
