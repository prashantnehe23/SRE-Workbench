import { useState } from "react";
import type { ApiClient } from "../api/client";
import type {
  ApiError,
  ApproverRole,
  SliList,
  SloList,
  SloOption,
  SloOptions,
  SloView,
} from "../api/types";
import { asApiError, ok, useLoad } from "../load";
import {
  type ObjectiveSli,
  ROLES,
  dateText,
  minutesText,
  objectiveText,
  optionTitle,
  percentText,
  roleLabel,
} from "./model";
import { Computed, ComputedNote, FactBadges, factFrame } from "../trust/Trust";
import { FineTune } from "./FineTune";

function Problem({ error }: { error: ApiError }) {
  return (
    <p role="alert" className="problem">
      <strong>{error.code}</strong>: {error.message}
    </p>
  );
}

function Objective({ sli, target }: { sli: ObjectiveSli | undefined; target: number }) {
  const text = objectiveText(sli, target);
  if (!text) return null;
  return (
    <>
      <p className="slo-objective">
        <strong>{text.headline}</strong>
      </p>
      <p className="muted">{text.detail}</p>
    </>
  );
}

function Card({
  o,
  sli,
  choice,
}: {
  o: SloOption;
  sli?: ObjectiveSli;
  /** Present while there is still a target to choose. */
  choice?: { selected: boolean; onSelect: () => void };
}) {
  const out = o.baseline_outcome;
  const used =
    out.budget_consumed_ratio === null
      ? null
      : percentText(out.budget_consumed_ratio);
  return (
    <article aria-label={optionTitle(o.name)} className="slo-option">
      <h3>{optionTitle(o.name)}</h3>
      <p className="slo-target">
        <Computed>{percentText(o.target)}</Computed>
      </p>
      <Objective sli={sli} target={o.target} />
      <ComputedNote>by the workbench from the baseline, not by a model.</ComputedNote>
      <p>
        Budget: <Computed tag={false}>{o.budget_events ?? "no"}</Computed> bad events at the baseline's volume,
        or <Computed tag={false}>{minutesText(o.budget_minutes)}</Computed> minutes of full outage in 30 days.
      </p>
      <p>
        {out.met === null ? (
          "No baseline to compare with."
        ) : out.met ? (
          <>
            Met by the baseline, which would have used <Computed tag={false}>{used}</Computed> of the budget.
          </>
        ) : (
          <>
            Missed by the baseline: it would have used <Computed tag={false}>{used}</Computed> of the budget.
          </>
        )}
      </p>
      {choice && (
        <label>
          <input
            type="radio"
            name="target"
            aria-label={`Choose the ${optionTitle(o.name)} target`}
            checked={choice.selected}
            onChange={choice.onSelect}
          />{" "}
          Choose this target
        </label>
      )}
    </article>
  );
}

type Row = { name: string; role: ApproverRole };

/** Who agrees to the chosen target. A named approver is required; the server checks it too. */
function AgreementForm({
  api,
  projectId,
  sliId,
  option,
  onDone,
}: {
  api: ApiClient;
  projectId: string;
  sliId: string;
  option: SloOption;
  onDone: () => void;
}) {
  const [rows, setRows] = useState<Row[]>([{ name: "", role: "sre" }]);
  const [error, setError] = useState<ApiError | null>(null);
  const [busy, setBusy] = useState(false);
  const named = rows.filter((r) => r.name.trim());
  const set = (i: number, patch: Partial<Row>) =>
    setRows(rows.map((r, j) => (j === i ? { ...r, ...patch } : r)));
  const submit = async () => {
    setError(null);
    setBusy(true);
    try {
      await ok(
        api.POST("/api/projects/{projectId}/slos", {
          params: { path: { projectId } },
          body: {
            sli_id: sliId,
            target: option.target,
            approvals: named.map((r) => ({
              name: r.name.trim(),
              role: r.role,
            })),
          },
        }),
      );
      onDone();
    } catch (e) {
      setError(asApiError(e, "The agreement could not be recorded."));
    } finally {
      setBusy(false);
    }
  };
  return (
    <form
      aria-label="Record the agreement"
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
    >
      <h3>Record the agreement</h3>
      <p>
        Target: <strong>{percentText(option.target)}</strong>, over a 30-day
        rolling window. Name each person who agrees to it and their role. At
        least one is needed.
      </p>
      {rows.map((r, i) => (
        <p key={i}>
          <label>
            Approver name
            <input
              value={r.name}
              onChange={(e) => set(i, { name: e.target.value })}
            />
          </label>{" "}
          <label>
            Role
            <select
              value={r.role}
              onChange={(e) => set(i, { role: e.target.value as ApproverRole })}
            >
              {ROLES.map((x) => (
                <option key={x.value} value={x.value}>
                  {x.label}
                </option>
              ))}
            </select>
          </label>{" "}
          {rows.length > 1 && (
            <button
              type="button"
              aria-label={`Remove approver ${i + 1}`}
              onClick={() => setRows(rows.filter((_, j) => j !== i))}
            >
              Remove
            </button>
          )}
        </p>
      ))}
      <p>
        <button
          type="button"
          onClick={() => setRows([...rows, { name: "", role: "sre" }])}
        >
          Add another approver
        </button>
      </p>
      <p>
        <button type="submit" disabled={busy || named.length === 0}>
          Record agreement
        </button>
      </p>
      {error && <Problem error={error} />}
    </form>
  );
}

/** The error budget policy of an agreed SLO: draft it, edit it, and have named people approve it. */
/** Portable definitions of the agreed SLO (R15). Plain links: the server writes the files. */
function ExportSection({ projectId, v }: { projectId: string; v: SloView }) {
  const base = `/api/projects/${encodeURIComponent(projectId)}/slos/${encodeURIComponent(v.slo.id)}/export`;
  return (
    <section aria-label="Export">
      <h3>Use it elsewhere</h3>
      <p className="muted">
        Download the agreed SLO with its three burn-rate alerts. The queries
        assume the OpenTelemetry spanmetrics connector.
        {v.origin !== "observed" &&
          " The files say that simulated data backs this target."}
      </p>
      <p>
        <a href={`${base}?format=openslo`} download="slo-openslo.yaml">
          Download OpenSLO YAML
        </a>{" "}
        <a
          href={`${base}?format=prometheus`}
          download="slo-prometheus-rules.yaml"
        >
          Download Prometheus rules
        </a>
      </p>
    </section>
  );
}

function PolicySection({
  api,
  projectId,
  v,
  onChanged,
}: {
  api: ApiClient;
  projectId: string;
  v: SloView;
  onChanged: () => void;
}) {
  const [editing, setEditing] = useState(false);
  const [text, setText] = useState("");
  const [actor, setActor] = useState("");
  const [approver, setApprover] = useState("");
  const [role, setRole] = useState<ApproverRole>("sre");
  const [error, setError] = useState<ApiError | null>(null);
  const [busy, setBusy] = useState(false);
  const params = { path: { projectId, sloId: v.slo.id } };
  const policy = v.error_budget_policy;
  const run = async (work: () => Promise<unknown>, fallback: string) => {
    setError(null);
    setBusy(true);
    try {
      await work();
      return true;
    } catch (e) {
      setError(asApiError(e, fallback));
      return false;
    } finally {
      setBusy(false);
    }
  };
  const draft = async () => {
    let drafted = "";
    const done = await run(async () => {
      const d = await ok(
        api.GET("/api/projects/{projectId}/slos/{sloId}/policy-draft", {
          params,
        }),
      );
      drafted = d.draft;
    }, "The draft could not be made.");
    if (done) {
      setText(drafted);
      setEditing(true);
    }
  };
  const save = async () => {
    const done = await run(
      () =>
        ok(
          api.PATCH("/api/projects/{projectId}/slos/{sloId}", {
            params,
            body: { actor: actor.trim(), error_budget_policy: text },
          }),
        ),
      "The policy could not be saved.",
    );
    if (done) {
      setEditing(false);
      onChanged();
    }
  };
  const approve = async () => {
    const done = await run(
      () =>
        ok(
          api.POST("/api/projects/{projectId}/slos/{sloId}/policy-approval", {
            params,
            body: { name: approver.trim(), role },
          }),
        ),
      "The approval could not be recorded.",
    );
    if (done) {
      setApprover("");
      onChanged();
    }
  };
  return (
    <section aria-label="Error budget policy">
      <h3>Error budget policy</h3>
      {editing ? (
        <form
          aria-label="Edit the policy"
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
        >
          <label>
            Policy
            <textarea
              rows={16}
              value={text}
              onChange={(e) => setText(e.target.value)}
            />
          </label>
          <p className="muted">
            {policy
              ? "Saving a changed policy means its approvals are taken back: it must be approved again."
              : "Nothing is saved until you save it, under your name."}
          </p>
          <label>
            Your name
            <input value={actor} onChange={(e) => setActor(e.target.value)} />
          </label>{" "}
          <button
            type="submit"
            disabled={busy || !actor.trim() || !text.trim()}
          >
            Save policy
          </button>{" "}
          <button type="button" onClick={() => setEditing(false)}>
            Cancel
          </button>
        </form>
      ) : policy ? (
        <>
          <pre className="policy">{policy}</pre>
          <p>
            <button
              type="button"
              onClick={() => {
                setText(policy);
                setEditing(true);
              }}
            >
              Edit policy
            </button>
          </p>
        </>
      ) : (
        <>
          <p>
            No policy yet. It says what the team does when the budget is spent
            or goes unspent, who is told, and when it is reviewed.
          </p>
          <p>
            <button type="button" disabled={busy} onClick={() => void draft()}>
              Draft a policy
            </button>{" "}
            <button
              type="button"
              onClick={() => {
                setText("");
                setEditing(true);
              }}
            >
              Write my own
            </button>
          </p>
        </>
      )}
      {policy && !editing && (
        <>
          <h4>Approval</h4>
          {v.policy_approvals.length === 0 ? (
            <p>Not approved yet. Nobody has approved this policy.</p>
          ) : (
            <div className="table-wrap" tabIndex={0}>
            <table aria-label="Who approved the policy">
              <thead>
                <tr>
                  <th>Name</th>
                  <th>Role</th>
                  <th>Approved on</th>
                </tr>
              </thead>
              <tbody>
                {v.policy_approvals.map((a, i) => (
                  <tr key={`${a.name}:${a.role}:${i}`}>
                    <td>{a.name}</td>
                    <td>{roleLabel(a.role)}</td>
                    <td>{dateText(a.at)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
            </div>
          )}
          <form
            aria-label="Approve the policy"
            onSubmit={(e) => {
              e.preventDefault();
              void approve();
            }}
          >
            <label>
              Approver name
              <input
                value={approver}
                onChange={(e) => setApprover(e.target.value)}
              />
            </label>{" "}
            <label>
              Role
              <select
                value={role}
                onChange={(e) => setRole(e.target.value as ApproverRole)}
              >
                {ROLES.map((x) => (
                  <option key={x.value} value={x.value}>
                    {x.label}
                  </option>
                ))}
              </select>
            </label>{" "}
            <button type="submit" disabled={busy || !approver.trim()}>
              Approve policy
            </button>
          </form>
        </>
      )}
      {error && <Problem error={error} />}
    </section>
  );
}

/** The agreement as it stands: the target, the window, who agreed it and what backs it (R8). */
function Agreed({ v, sli }: { v: SloView; sli?: ObjectiveSli }) {
  return (
    <section aria-label="Agreed SLO" {...factFrame(v.slo.envelope.status, v.slo.id)}>
      <h3>
        Agreed SLO <FactBadges envelope={v.slo.envelope} />
      </h3>
      <p className="slo-target">{percentText(v.slo.target)}</p>
      <Objective sli={sli} target={v.slo.target} />
      <p>
        Over a window of {v.window_days} days, rolling. Recorded on{" "}
        {dateText(v.created_at)}.
      </p>
      <p>
        <span className="tag synthetic-tag">{v.origin}</span>{" "}
        {v.origin === "synthetic" && (
          <>
            Only synthetic data backs this agreement. Observe production for a
            period, then revisit it.
          </>
        )}
        {v.origin === "observed" && <>Backed by imported telemetry.</>}
        {v.origin === "mixed" && (
          <>Backed by a simulated baseline and imported telemetry.</>
        )}
      </p>
      <div className="table-wrap" tabIndex={0}>
      <table aria-label="Who agreed">
        <thead>
          <tr>
            <th>Name</th>
            <th>Role</th>
            <th>Agreed on</th>
          </tr>
        </thead>
        <tbody>
          {v.approvals.map((a, i) => (
            <tr key={`${a.name}:${a.role}:${i}`}>
              <td>{a.name}</td>
              <td>{roleLabel(a.role)}</td>
              <td>{dateText(a.at)}</td>
            </tr>
          ))}
        </tbody>
      </table>
      </div>
    </section>
  );
}

function Options({
  api,
  projectId,
  sliId,
  value,
  agreement,
  sli,
  onAgreed,
}: {
  api: ApiClient;
  projectId: string;
  sliId: string;
  sli?: ObjectiveSli;
  value: SloOptions;
  agreement: SloView | null;
  onAgreed: () => void;
}) {
  const [selected, setSelected] = useState<string | null>(null);
  const option = value.options.find((o) => o.name === selected) ?? null;
  return (
    <>
      <p>
        <span className="tag synthetic-tag">synthetic</span> These options come
        from baseline {value.simulation_id}, a simulation, not from production.
      </p>
      {value.requires_production_observation && (
        <p role="note" aria-label="Production observation" className="problem">
          Only synthetic data backs these options. Observe production for a
          period before committing to any of them.
        </p>
      )}
      <div className="slo-options">
        {value.options.map((o) => (
          <Card
            key={o.name}
            o={o}
            sli={sli}
            choice={
              agreement
                ? undefined
                : {
                    selected: selected === o.name,
                    onSelect: () => setSelected(o.name),
                  }
            }
          />
        ))}
      </div>
      <FineTune
        api={api}
        projectId={projectId}
        sliId={sliId}
        simulationId={value.simulation_id}
        start={value.options.find((o) => o.name === "balanced")?.target ?? 0.99}
      />
      {!agreement && option && (
        <AgreementForm
          key={option.name}
          api={api}
          projectId={projectId}
          sliId={sliId}
          option={option}
          onDone={onAgreed}
        />
      )}
      <section aria-label="Explanation">
        <h3>What these mean</h3>
        {value.explanation.split("\n\n").map((p) => (
          <p key={p}>{p}</p>
        ))}
      </section>
    </>
  );
}

export function SloOptionsScreen({
  api,
  projectId,
  onGoToBaseline,
}: {
  api: ApiClient;
  projectId: string;
  onGoToBaseline: () => void;
}) {
  const slis = useLoad<SliList>(`slo-slis:${projectId}`, () =>
    ok(
      api.GET("/api/projects/{projectId}/slis", {
        params: { path: { projectId } },
      }),
    ),
  );
  const approved =
    slis.state === "ready"
      ? slis.value.slis.filter((s) => s.sli.envelope.status === "approved")
      : [];
  const [picked, setPicked] = useState("");
  const chosen = picked || approved[0]?.sli.id || "";
  const options = useLoad<SloOptions>(
    chosen ? `slo-options:${projectId}:${chosen}` : null,
    () =>
      ok(
        api.GET("/api/projects/{projectId}/slis/{sliId}/slo-options", {
          params: { path: { projectId, sliId: chosen } },
        }),
      ),
  );
  const chosenSli = approved.find((s) => s.sli.id === chosen)?.sli;
  const [version, setVersion] = useState(0);
  const slos = useLoad<SloList>(`slos:${projectId}:${version}`, () =>
    ok(
      api.GET("/api/projects/{projectId}/slos", {
        params: { path: { projectId } },
      }),
    ),
  );
  const agreement =
    slos.state === "ready"
      ? (slos.value.slos.find((s) => s.sli_id === chosen) ?? null)
      : null;
  return (
    <section aria-label="SLO options">
      <h2>SLO options</h2>
      <p className="legend">
        Three candidate targets for an approved SLI, worked out from its
        baseline. They are a starting point for a conversation: choosing and
        agreeing a target comes next, and it is for people to decide.
      </p>
      {slis.state === "loading" && <p>Loading the SLIs…</p>}
      {slis.state === "error" && <Problem error={slis.error} />}
      {slis.state === "ready" && approved.length === 0 && (
        <p>
          No approved SLIs yet. Approve the SLI stage, run a baseline, then come
          back here.
        </p>
      )}
      {approved.length > 0 && (
        <label>
          SLI
          <select value={chosen} onChange={(e) => setPicked(e.target.value)}>
            {approved.map((s) => (
              <option key={s.sli.id} value={s.sli.id}>
                {s.sli.name}
              </option>
            ))}
          </select>
        </label>
      )}
      {chosen && agreement && (
        <>
          <Agreed v={agreement} sli={chosenSli} />
          <PolicySection
            api={api}
            projectId={projectId}
            v={agreement}
            onChanged={() => setVersion((n) => n + 1)}
          />
          <ExportSection projectId={projectId} v={agreement} />
        </>
      )}
      {chosen && options.state === "loading" && <p>Working out the options…</p>}
      {chosen && options.state === "error" && (
        <>
          <Problem error={options.error} />
          {options.error.code === "conflict" && (
            <p>
              <button type="button" onClick={onGoToBaseline}>
                Go to the baseline
              </button>
            </p>
          )}
        </>
      )}
      {chosen && options.state === "ready" && (
        <Options
          key={chosen}
          api={api}
          projectId={projectId}
          sliId={chosen}
          value={options.value}
          agreement={agreement}
          sli={chosenSli}
          onAgreed={() => setVersion((n) => n + 1)}
        />
      )}
    </section>
  );
}
