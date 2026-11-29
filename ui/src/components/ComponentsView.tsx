import { useRef, useState } from "react";
import type { ApiClient } from "../api/client";
import type { ComponentDetail, ComponentList, EvidenceDetail, RuleKind, RuleNode } from "../api/types";
import { asApiError, ok, useLoad } from "../load";
import {
  percent,
  retriesText,
  RULE_KIND_LABELS,
  RULE_KINDS,
  SOURCE_LABELS,
  statusLabel,
  timeoutText,
} from "./model";

type Evidence = ComponentDetail["evidence"][number];

function evidenceFor(detail: ComponentDetail, ref: string): Evidence | undefined {
  return detail.evidence.find((e) => e.id === ref);
}

/** `src/pay.go:4-5`: the file and lines the fact cites. Opening it shows those lines, read from the
 *  repository at the commit the fact cites. */
function EvidenceLink({ api, projectId, evidence }: { api: ApiClient; projectId: string; evidence: Evidence | undefined }) {
  const [open, setOpen] = useState(false);
  const loaded = useLoad<EvidenceDetail>(
    open && evidence ? `evidence:${projectId}:${evidence.id}` : null,
    () => ok(api.GET("/api/projects/{projectId}/evidence/{evidenceId}", { params: { path: { projectId, evidenceId: evidence?.id ?? "" } } })),
  );
  if (!evidence) return <span className="muted">no evidence recorded</span>;
  return (
    <span>
      <a
        href={`#${evidence.id}`}
        className="evidence-link"
        aria-expanded={open}
        onClick={(e) => {
          e.preventDefault();
          setOpen((o) => !o);
        }}
      >
        {evidence.name}
      </a>
      {open && loaded.state === "loading" && <span className="muted"> loading…</span>}
      {open && loaded.state === "error" && (
        <span role="alert" className="problem">
          {" "}
          {loaded.error.code}: {loaded.error.message}
        </span>
      )}
      {open && loaded.state === "ready" && (
        <pre className="excerpt" aria-label={`Cited code ${evidence.name}`}>
          {loaded.value.excerpt ?? "The source is not available here: no repository is registered for this project."}
        </pre>
      )}
    </span>
  );
}

function Badges({ envelope }: { envelope: RuleNode["body"]["envelope"] }) {
  return (
    <>
      <span className="tag">source: {SOURCE_LABELS[envelope.source]}</span>
      <span className="tag">confidence {percent(envelope.confidence)}</span>
      <span className="tag" data-status={envelope.status}>
        {statusLabel(envelope.status)}
      </span>
    </>
  );
}

interface RuleProps {
  api: ApiClient;
  projectId: string;
  rule: RuleNode;
  evidence: Evidence | undefined;
  canEdit: boolean;
  onChanged: () => void;
}

function Rule({ api, projectId, rule, evidence, canEdit, onChanged }: RuleProps) {
  const [mode, setMode] = useState<"view" | "edit" | "reject">("view");
  const [statement, setStatement] = useState(rule.body.statement);
  const [kind, setKind] = useState<RuleKind>(rule.body.kind);
  const [editor, setEditor] = useState("");
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);

  async function submit(kindOfChange: "edit" | "reject") {
    setBusy(true);
    setProblem(null);
    try {
      const path = { projectId, ruleId: rule.id };
      if (kindOfChange === "edit") {
        const result = await ok(
          api.PUT("/api/projects/{projectId}/rules/{ruleId}", {
            params: { path },
            body: { editor_name: editor, kind, statement },
          }),
        );
        setNote(
          result.unverified_reason
            ? `Saved as your wording, but not verified: ${result.unverified_reason}`
            : "Saved and verified against the code.",
        );
      } else {
        await ok(
          api.POST("/api/projects/{projectId}/rules/{ruleId}/reject", {
            params: { path },
            body: { editor_name: editor, reason: reason.trim() === "" ? null : reason },
          }),
        );
      }
      setMode("view");
      onChanged();
    } catch (error) {
      const e = asApiError(error, "The change could not be saved.");
      setProblem(`${e.code}: ${e.message}`);
    } finally {
      setBusy(false);
    }
  }

  const kindLabel = (RULE_KIND_LABELS as Record<string, string>)[rule.body.kind] ?? rule.body.kind;
  return (
    <li className="rule" data-status={rule.body.envelope.status}>
      <p className="rule-statement">
        <strong>{kindLabel}.</strong> {rule.body.statement}
      </p>
      <p>
        <Badges envelope={rule.body.envelope} /> <EvidenceLink api={api} projectId={projectId} evidence={evidence} />
      </p>
      {rule.body.envelope.status === "proposed" && (
        <p className="notice">
          Not verified: nothing has confirmed that the cited code supports this rule. Confirm it, correct it or reject it.
        </p>
      )}
      {note && <p role="status">{note}</p>}
      {mode === "view" && canEdit && (
        <p>
          <button
            type="button"
            onClick={() => {
              // Start from what the rule says now, not from an earlier edit.
              setStatement(rule.body.statement);
              setKind(rule.body.kind);
              setMode("edit");
            }}
          >
            Edit
          </button>{" "}
          <button type="button" onClick={() => setMode("reject")}>
            Reject
          </button>
        </p>
      )}
      {mode !== "view" && (
        <form
          aria-label={mode === "edit" ? `Edit rule ${rule.id}` : `Reject rule ${rule.id}`}
          onSubmit={(event) => {
            event.preventDefault();
            void submit(mode);
          }}
        >
          {mode === "edit" && (
            <>
              <label>
                What the rule says
                <textarea value={statement} onChange={(e) => setStatement(e.target.value)} rows={3} maxLength={2000} required />
              </label>
              <label>
                Kind
                <select value={kind} onChange={(e) => setKind(RULE_KINDS.find((k) => k === e.target.value) ?? kind)}>
                  {RULE_KINDS.map((k) => (
                    <option key={k} value={k}>
                      {RULE_KIND_LABELS[k]}
                    </option>
                  ))}
                </select>
              </label>
            </>
          )}
          {mode === "reject" && (
            <label>
              Why (optional)
              <input value={reason} onChange={(e) => setReason(e.target.value)} />
            </label>
          )}
          <label>
            Your name
            <input value={editor} onChange={(e) => setEditor(e.target.value)} required />
          </label>
          {problem && (
            <p role="alert" className="problem">
              {problem}
            </p>
          )}
          <button type="submit" disabled={busy || editor.trim() === ""}>
            {mode === "edit" ? "Save my wording" : "Reject this rule"}
          </button>{" "}
          <button type="button" onClick={() => setMode("view")} disabled={busy}>
            Cancel
          </button>
        </form>
      )}
    </li>
  );
}

function Detail({ api, projectId, componentId, canEdit }: { api: ApiClient; projectId: string; componentId: string; canEdit: boolean }) {
  const [version, setVersion] = useState(0);
  const loaded = useLoad<ComponentDetail>(`component:${projectId}:${componentId}:${version}`, () =>
    ok(api.GET("/api/projects/{projectId}/components/{componentId}", { params: { path: { projectId, componentId } } })),
  );
  // While a reload runs after a change, keep showing the last answer so a note about the change
  // (saved, not verified) is not thrown away with the list.
  const last = useRef<ComponentDetail | null>(null);
  if (loaded.state === "ready") last.current = loaded.value;
  if (loaded.state === "loading" && last.current === null) return <p>Loading the component…</p>;
  if (loaded.state === "error") {
    return (
      <p role="alert" className="problem">
        <strong>{loaded.error.code}</strong>: {loaded.error.message}
      </p>
    );
  }
  const d = loaded.state === "ready" ? loaded.value : (last.current as ComponentDetail);
  const c = d.component;
  return (
    <section aria-label={`Component ${c.name}`} className="fact-panel">
      <h3>{c.name}</h3>
      <p className="muted">
        {c.body.service_id} · <Badges envelope={c.body.envelope} />
      </p>
      {!canEdit && (
        <p className="notice">Rules can be changed only while the Code stage is awaiting approval.</p>
      )}
      <h4>Calls</h4>
      {d.calls.length === 0 ? (
        <p className="muted">No outbound calls found.</p>
      ) : (
        <ul aria-label="Calls">
          {d.calls.map((call) => (
            <li key={call.id}>
              → {call.to} ({call.body.protocol}, {call.body.mode}): timeout {timeoutText(call.body.timeout_ms)}, {retriesText(call.body.retries)}{" "}
              <Badges envelope={call.body.envelope} />{" "}
              <EvidenceLink api={api} projectId={projectId} evidence={evidenceFor(d, call.body.envelope.evidence_ref)} />
            </li>
          ))}
        </ul>
      )}
      <h4>Rules</h4>
      {d.rules.length === 0 ? (
        <p className="muted">No rules found for this component.</p>
      ) : (
        <ul aria-label="Rules" className="rules">
          {d.rules.map((rule) => (
            <Rule
              key={rule.id}
              api={api}
              projectId={projectId}
              rule={rule}
              evidence={evidenceFor(d, rule.body.envelope.evidence_ref)}
              canEdit={canEdit}
              onChanged={() => setVersion((v) => v + 1)}
            />
          ))}
        </ul>
      )}
    </section>
  );
}

export function ComponentsView({
  api,
  projectId,
  selected,
  onSelect,
  canEdit,
}: {
  api: ApiClient;
  projectId: string;
  selected: string | null;
  onSelect: (componentId: string | null) => void;
  canEdit: boolean;
}) {
  const loaded = useLoad<ComponentList>(`components:${projectId}`, () =>
    ok(api.GET("/api/projects/{projectId}/components", { params: { path: { projectId } } })),
  );
  return (
    <section aria-label="Components">
      <h2>Components</h2>
      {loaded.state === "loading" && <p>Loading the components…</p>}
      {loaded.state === "error" && (
        <p role="alert" className="problem">
          <strong>{loaded.error.code}</strong>: {loaded.error.message}
        </p>
      )}
      {loaded.state === "ready" && loaded.value.components.length === 0 && (
        <p>No components yet. They appear once the code stage has run.</p>
      )}
      {loaded.state === "ready" && loaded.value.components.length > 0 && (
        <div className="topology-body">
          <ul aria-label="Component list" className="fact-list">
            {loaded.value.components.map((c) => (
              <li key={c.id}>
                <button type="button" aria-pressed={selected === c.id} onClick={() => onSelect(selected === c.id ? null : c.id)}>
                  {c.name}
                </button>
                <span className="muted"> {c.body.service_id}</span>
              </li>
            ))}
          </ul>
          <aside aria-label="Component detail" className="topology-side">
            {selected ? (
              <Detail api={api} projectId={projectId} componentId={selected} canEdit={canEdit} />
            ) : (
              <p className="muted">Choose a component to see its rules, timeouts and retries, with the code each comes from.</p>
            )}
          </aside>
        </div>
      )}
    </section>
  );
}
