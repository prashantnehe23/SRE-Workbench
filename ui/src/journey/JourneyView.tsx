import { useState } from "react";
import type { ApiClient } from "../api/client";
import type { JourneyDescription, JourneyKind, JourneyStep, JourneyView as View } from "../api/types";
import { FactBadges, factFrame } from "../trust/Trust";
import { asApiError, ok, useLoad } from "../load";
import type { ApiError } from "../api/types";

export const KIND_LABELS: Record<JourneyKind, string> = {
  request_response: "Request and response (a person waits for an answer)",
  data_pipeline: "Data pipeline (data moves on a schedule or stream)",
  storage: "Storage (the thing kept safe is data)",
};

const EMPTY: JourneyDescription = {
  name: "",
  kind: "request_response",
  description: "",
  business_impact: "",
  entry_point: "",
};

function Problem({ error }: { error: ApiError }) {
  return (
    <p role="alert" className="problem">
      <strong>{error.code}</strong>: {error.message}
    </p>
  );
}

function Form({
  api,
  projectId,
  initial,
  onDone,
}: {
  api: ApiClient;
  projectId: string;
  initial: JourneyDescription;
  onDone: () => void;
}) {
  const [form, setForm] = useState(initial);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ApiError | null>(null);
  const set = <K extends keyof JourneyDescription>(key: K, value: JourneyDescription[K]) =>
    setForm((f) => ({ ...f, [key]: value }));
  const submit = async () => {
    setBusy(true);
    setError(null);
    try {
      await ok(api.PUT("/api/projects/{projectId}/journey", { params: { path: { projectId } }, body: form }));
      onDone();
    } catch (e) {
      setError(asApiError(e, "The journey could not be described."));
    } finally {
      setBusy(false);
    }
  };
  const missing = !form.name.trim() || !form.description.trim() || !form.entry_point.trim();
  return (
    <form
      aria-label="Describe the journey"
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
    >
      <label>
        Name
        <input value={form.name} onChange={(e) => set("name", e.target.value)} />
      </label>
      <label>
        Kind
        <select value={form.kind} onChange={(e) => set("kind", e.target.value as JourneyKind)}>
          {(Object.keys(KIND_LABELS) as JourneyKind[]).map((k) => (
            <option key={k} value={k}>
              {KIND_LABELS[k]}
            </option>
          ))}
        </select>
      </label>
      <label>
        Description
        <textarea rows={4} value={form.description} onChange={(e) => set("description", e.target.value)} />
      </label>
      <label>
        Business impact
        <input value={form.business_impact} onChange={(e) => set("business_impact", e.target.value)} />
      </label>
      <label>
        Entry point
        <input
          value={form.entry_point}
          placeholder="frontend POST /api/checkout"
          onChange={(e) => set("entry_point", e.target.value)}
        />
      </label>
      <p className="muted">
        The entry point is the service and the name of the first request it handles, for example
        <code> frontend POST /api/checkout</code>. The model turns the description into ordered steps; you check them.
      </p>
      <button type="submit" disabled={busy || missing}>
        {initial.name ? "Describe again" : "Propose steps"}
      </button>
      {busy && <span role="status"> Asking the model…</span>}
      {error && <Problem error={error} />}
    </form>
  );
}

function Step({
  api,
  projectId,
  step,
  canEdit,
  onChanged,
}: {
  api: ApiClient;
  projectId: string;
  step: JourneyStep;
  canEdit: boolean;
  onChanged: () => void;
}) {
  const [editing, setEditing] = useState(false);
  const [name, setName] = useState(step.name);
  const [description, setDescription] = useState(step.description);
  const [actor, setActor] = useState("");
  const [error, setError] = useState<ApiError | null>(null);
  const save = async () => {
    setError(null);
    try {
      await ok(
        api.PATCH("/api/projects/{projectId}/journey/steps/{position}", {
          params: { path: { projectId, position: step.position } },
          body: { name, description, actor },
        }),
      );
      setEditing(false);
      onChanged();
    } catch (e) {
      setError(asApiError(e, "The step could not be saved."));
    }
  };
  const env = step.envelope;
  return (
    <li {...factFrame(env.status, step.id)}>
      <strong>
        {step.position}. {step.name}
      </strong>
      <FactBadges envelope={env} />
      <p>{step.description}</p>
      {canEdit && !editing && (
        <button type="button" onClick={() => setEditing(true)}>
          Edit step {step.position}
        </button>
      )}
      {editing && (
        <form
          aria-label={`Edit step ${step.position}`}
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
        >
          <label>
            Step name
            <input value={name} onChange={(e) => setName(e.target.value)} />
          </label>
          <label>
            Step description
            <textarea rows={2} value={description} onChange={(e) => setDescription(e.target.value)} />
          </label>
          <label>
            Your name
            <input value={actor} onChange={(e) => setActor(e.target.value)} />
          </label>
          <button type="submit" disabled={!name.trim() || !description.trim() || !actor.trim()}>
            Save step
          </button>
          <button type="button" onClick={() => setEditing(false)}>
            Cancel
          </button>
          {error && <Problem error={error} />}
        </form>
      )}
    </li>
  );
}

export function JourneyView({
  api,
  projectId,
  canEdit,
  onChanged,
}: {
  api: ApiClient;
  projectId: string;
  /** True while the journey stage is awaiting approval. */
  canEdit: boolean;
  /** Called after the journey was described again or a step was edited, so stage statuses reload. */
  onChanged: () => void;
}) {
  const [version, setVersion] = useState(0);
  const loaded = useLoad<View | null>(`journey:${projectId}:${version}`, async () => {
    try {
      return await ok(api.GET("/api/projects/{projectId}/journey", { params: { path: { projectId } } }));
    } catch (e) {
      const error = asApiError(e, "The journey could not be read.");
      if (error.code === "not_found") return null;
      throw error;
    }
  });
  const reload = () => {
    setVersion((v) => v + 1);
    onChanged();
  };
  return (
    <section aria-label="Journey">
      <h2>Journey</h2>
      {loaded.state === "loading" && <p>Loading the journey…</p>}
      {loaded.state === "error" && <Problem error={loaded.error} />}
      {loaded.state === "ready" && (
        <>
          <Form
            key={loaded.value ? loaded.value.journey.id : "new"}
            api={api}
            projectId={projectId}
            initial={
              loaded.value
                ? {
                    name: loaded.value.journey.name,
                    kind: loaded.value.journey.kind,
                    description: loaded.value.journey.description,
                    business_impact: loaded.value.journey.business_impact,
                    entry_point: loaded.value.journey.entry_point,
                  }
                : EMPTY
            }
            onDone={reload}
          />
          {loaded.value ? (
            <>
              <p {...factFrame(loaded.value.journey.envelope.status, loaded.value.journey.id)}>
                Journey <strong>{loaded.value.journey.name}</strong>
                <FactBadges envelope={loaded.value.journey.envelope} />
              </p>
              <h3>Steps</h3>
              <p className="muted">
                The model proposed these from your description. A step you edit becomes yours; the journey is agreed when
                the stage is approved.
              </p>
              <ol aria-label="Steps" className="rules">
                {loaded.value.steps.map((s) => (
                  <Step key={`${s.id}:${s.envelope.source}`} api={api} projectId={projectId} step={s} canEdit={canEdit} onChanged={reload} />
                ))}
              </ol>
            </>
          ) : (
            <p className="muted">No journey yet. Describe it above and the model proposes its steps.</p>
          )}
        </>
      )}
    </section>
  );
}
