// S13.2: the gate card at the foot of a design step. It lists what blocks the gate, from the API, and
// approves the step's waiting stages in one go: the name, role and an optional comment are asked once,
// and the server writes one approval per waiting stage (R4). Approve stays disabled while a blocker
// remains; a refusal is shown as the server words it.
import { useId, useRef, useState } from "react";
import type { ApiClient } from "../api/client";
import type { ApiError } from "../api/types";
import type { components } from "../api/schema";
import { asApiError, ok, useLoad } from "../load";
import { STAGE_LABELS } from "../stages";

type StepGate = components["schemas"]["StepGate"];
export type GatedStep = components["schemas"]["StepId"];

/** What approving a step approves, in words ("Approve SLIs", not "Approve slis"). */
const ACTION: Record<GatedStep, string> = {
  journey: "the journey",
  topology: "the topology",
  fmea: "failure modes",
  sli: "SLIs",
  slo: "SLOs",
};

function title(g: StepGate): string {
  return g.gate === null ? "Journey approval" : `Gate ${g.gate} · ${g.label}`;
}

export function GateCard({
  api,
  projectId,
  step,
  version,
  onChanged,
}: {
  api: ApiClient;
  projectId: string;
  step: GatedStep;
  /** Changes when the stages change, so the card reads the gate again. */
  version: number;
  onChanged: () => void;
}) {
  const [mine, setMine] = useState(0);
  const loaded = useLoad<StepGate | undefined>(`gate:${projectId}:${step}:${version}:${mine}`, async () => {
    const v = await ok(api.GET("/api/projects/{projectId}/steps", { params: { path: { projectId } } }));
    return v.steps.find((g) => g.step === step);
  });
  const [name, setName] = useState("");
  const [role, setRole] = useState<"sre" | "development" | "business">("sre");
  const [comment, setComment] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ApiError | null>(null);
  const why = useId();
  const needName = useId();
  // While the gate is read again after a change, keep showing the last answer.
  const last = useRef<StepGate | undefined>(undefined);
  if (loaded.state === "ready") last.current = loaded.value;

  if (loaded.state === "loading" && !last.current) return <p className="muted">Reading the gate…</p>;
  if (loaded.state === "error")
    return (
      <p role="alert" className="problem">
        <strong>{loaded.error.code}</strong>: {loaded.error.message}
      </p>
    );
  const g = loaded.state === "ready" ? loaded.value : last.current;
  if (!g) return null;

  const approve = async () => {
    setError(null);
    setBusy(true);
    try {
      await ok(
        api.POST("/api/projects/{projectId}/steps/{step}/approve", {
          params: { path: { projectId, step } },
          body: { approver_name: name, approver_role: role, comment: comment.trim() || null },
        }),
      );
      setMine((v) => v + 1);
      onChanged();
    } catch (e) {
      setError(asApiError(e, "The step could not be approved."));
    } finally {
      setBusy(false);
    }
  };

  const stages = (list: typeof g.stages) => list.map((s) => STAGE_LABELS[s]).join(", ");
  return (
    <section aria-label={title(g)} className="gate-card" data-passed={g.passed}>
      <div className="gate-head">
        <h3>{g.gate === null ? `Approve ${ACTION[g.step]}` : `Gate ${g.gate} · Approve ${ACTION[g.step]}`}</h3>
        {g.passed ? (
          <span className="pill ok">{g.gate === null ? "The journey is approved." : `Gate ${g.gate} is passed.`}</span>
        ) : g.awaiting.length > 0 ? (
          <span className="pill wait">Waiting for approval: {stages(g.awaiting)}</span>
        ) : null}
      </div>
      {!g.passed && g.blockers.length > 0 && (
        <ul id={why} className="blockers" aria-label="What blocks this gate">
          {g.blockers.map((b, i) => (
            <li key={`${b.code}:${i}`} data-code={b.code}>
              {b.message}
            </li>
          ))}
        </ul>
      )}
      {!g.passed && g.warnings.length > 0 && (
        <ul className="warnings" aria-label="Accepted as they stand if you approve">
          {g.warnings.map((w, i) => (
            <li key={`${w.code}:${i}`} data-code={w.code}>
              {w.message}
            </li>
          ))}
        </ul>
      )}
      {!g.passed && g.remaining.length > 0 && g.awaiting.length > 0 && (
        <p className="muted">Then still to run in this step: {stages(g.remaining)}.</p>
      )}
      {step === "slo" ? (
        <p className="muted">
          SLOs are agreed on this screen, each with its named approvers. The gate passes when every approved SLI has
          one.
        </p>
      ) : (
        !g.passed && (
          <form
            aria-label={`Approve ${g.label}`}
            onSubmit={(e) => {
              e.preventDefault();
              void approve();
            }}
          >
            <p className="muted">
              Approving records one approval per waiting stage in your name; what they produced becomes what the next
              step works from (R4).
            </p>
            <div className="gate-fields">
              <label>
                Your name
                <input value={name} onChange={(e) => setName(e.target.value)} required />
              </label>
              <label>
                Role
                <select value={role} onChange={(e) => setRole(e.target.value as typeof role)}>
                  <option value="sre">SRE</option>
                  <option value="development">Development</option>
                  <option value="business">Business</option>
                </select>
              </label>
              <label>
                Comment (optional)
                <input value={comment} onChange={(e) => setComment(e.target.value)} />
              </label>
            </div>
            <button
              type="submit"
              className="primary"
              disabled={!g.approvable || g.blockers.length > 0 || busy || !name.trim()}
              aria-describedby={g.blockers.length > 0 ? why : !name.trim() ? needName : undefined}
            >
              {`Approve ${ACTION[g.step]}`}
            </button>
            {g.blockers.length === 0 && !name.trim() && (
              <span id={needName} className="muted">
                {" "}
                Enter your name to approve.
              </span>
            )}
          </form>
        )
      )}
      {error && (
        <p role="alert" className="problem">
          <strong>{error.code}</strong>: {error.message}
        </p>
      )}
    </section>
  );
}
