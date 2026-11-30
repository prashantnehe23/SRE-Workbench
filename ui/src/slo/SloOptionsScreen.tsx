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
  ROLES,
  dateText,
  minutesText,
  optionTitle,
  percentText,
  roleLabel,
} from "./model";

function Problem({ error }: { error: ApiError }) {
  return (
    <p role="alert" className="problem">
      <strong>{error.code}</strong>: {error.message}
    </p>
  );
}

function Card({
  o,
  choice,
}: {
  o: SloOption;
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
      <p className="slo-target">{percentText(o.target)}</p>
      <p>
        Budget: {o.budget_events ?? "no"} bad events at the baseline's volume,
        or {minutesText(o.budget_minutes)} minutes of full outage in 30 days.
      </p>
      <p>
        {out.met === null
          ? "No baseline to compare with."
          : out.met
            ? `Met by the baseline, which would have used ${used} of the budget.`
            : `Missed by the baseline: it would have used ${used} of the budget.`}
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

/** The agreement as it stands: the target, the window, who agreed it and what backs it (R8). */
function Agreed({ v }: { v: SloView }) {
  return (
    <section aria-label="Agreed SLO">
      <h3>Agreed SLO</h3>
      <p className="slo-target">{percentText(v.slo.target)}</p>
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
    </section>
  );
}

function Options({
  api,
  projectId,
  sliId,
  value,
  agreement,
  onAgreed,
}: {
  api: ApiClient;
  projectId: string;
  sliId: string;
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
      {chosen && agreement && <Agreed v={agreement} />}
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
          onAgreed={() => setVersion((n) => n + 1)}
        />
      )}
    </section>
  );
}
