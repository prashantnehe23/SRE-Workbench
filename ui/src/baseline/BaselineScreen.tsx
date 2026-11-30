import { useEffect, useState } from "react";
import type { ApiClient } from "../api/client";
import type { ApiError, Simulation, SliList } from "../api/types";
import { asApiError, ok, useLoad } from "../load";
import { msText, ratioSentence, ratioText, thresholdText } from "./model";

const POLL_MS = 1000;

function Problem({ error }: { error: ApiError }) {
  return (
    <p role="alert" className="problem">
      <strong>{error.code}</strong>: {error.message}
    </p>
  );
}

/** Marks a figure as coming from a simulation (R8). */
function Synthetic() {
  return <span className="tag synthetic-tag">synthetic</span>;
}

function Report({ sim, sliName }: { sim: Simulation; sliName: string }) {
  const b = sim.baseline;
  if (!b) return null;
  const unit = b.threshold?.unit;
  return (
    <section aria-label="Baseline report">
      <h3>
        Baseline of {sliName} <Synthetic />
      </h3>
      <p className="muted">{sim.basis}</p>
      <p>{ratioSentence(b)}</p>
      <h4>
        Latency <Synthetic />
      </h4>
      <p className="legend">
        Percentiles are shown to help read the numbers; they are display only.
        The SLI is the share of good events, not a percentile.
      </p>
      <div className="table-wrap" tabIndex={0}>
      <table aria-label="Latency percentiles">
        <thead>
          <tr>
            <th>p50</th>
            <th>p95</th>
            <th>p99</th>
          </tr>
        </thead>
        <tbody>
          <tr>
            <td>{msText(b.p50_ms)}</td>
            <td>{msText(b.p95_ms)}</td>
            <td>{msText(b.p99_ms)}</td>
          </tr>
        </tbody>
      </table>
      </div>
      {b.threshold_explorer.length > 0 && (
        <>
          <h4>
            Threshold explorer <Synthetic />
          </h4>
          <p className="legend">
            The same run, scored against other thresholds, to see where a
            threshold would sit.
          </p>
          <div className="table-wrap" tabIndex={0}>
          <table aria-label="Threshold explorer">
            <thead>
              <tr>
                <th>Threshold</th>
                <th>Good events</th>
              </tr>
            </thead>
            <tbody>
              {b.threshold_explorer.map((p) => (
                <tr
                  key={p.threshold}
                  data-current={b.threshold?.value === p.threshold}
                >
                  <td>{thresholdText(p.threshold, unit)}</td>
                  <td>{ratioText(p.ratio)}</td>
                </tr>
              ))}
            </tbody>
          </table>
          </div>
        </>
      )}
      {b.observed && (
        <fieldset aria-label="Observed">
          <legend>
            Imported telemetry{" "}
            <span className="tag observed-tag">observed</span>
          </legend>
          <p>
            {ratioText(b.observed.ratio)} of {b.observed.valid} valid spans were
            good. These come from telemetry that was imported, not from the
            simulation above.
          </p>
        </fieldset>
      )}
    </section>
  );
}

export function BaselineScreen({
  api,
  projectId,
  simulationId,
  onOpen,
  onChanged,
}: {
  api: ApiClient;
  projectId: string;
  /** The simulation shown, kept in the address so a reload shows the same one (R17). */
  simulationId: string | null;
  onOpen: (id: string | null) => void;
  onChanged: () => void;
}) {
  const slis = useLoad<SliList>(`baseline-slis:${projectId}`, () =>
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
  const [sliId, setSliId] = useState("");
  const [rate, setRate] = useState("20");
  const [seconds, setSeconds] = useState("10");
  const [error, setError] = useState<ApiError | null>(null);
  const [sim, setSim] = useState<Simulation | null>(null);

  // The SLI of the simulation on show wins, so the picker and the report always agree.
  const shown =
    sim && approved.some((s) => s.sli.id === sim.sli_id) ? sim.sli_id : "";
  const chosen = sliId || shown || approved[0]?.sli.id || "";

  // Follow the simulation named in the address until it is no longer running.
  useEffect(() => {
    if (!simulationId) {
      setSim(null);
      return;
    }
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      try {
        const next = await ok(
          api.GET("/api/projects/{projectId}/simulations/{simulationId}", {
            params: { path: { projectId, simulationId } },
          }),
        );
        if (!live) return;
        setSim(next);
        if (next.status === "running")
          timer = setTimeout(() => void poll(), POLL_MS);
        else onChanged();
      } catch (e) {
        if (live) setError(asApiError(e, "The simulation could not be read."));
      }
    };
    void poll();
    return () => {
      live = false;
      if (timer) clearTimeout(timer);
    };
    // `onChanged` and `api` are rebuilt every render; the simulation and project say when to poll again.
  }, [projectId, simulationId]);

  const start = async () => {
    setError(null);
    try {
      const started = await ok(
        api.POST("/api/projects/{projectId}/simulations", {
          params: { path: { projectId } },
          body: {
            sli_id: chosen,
            arrival_rate_per_second: Number(rate),
            duration_seconds: Number(seconds),
          },
        }),
      );
      setSim(started);
      onChanged();
      onOpen(started.id);
    } catch (e) {
      setError(asApiError(e, "The baseline could not be started."));
    }
  };

  return (
    <section aria-label="Baseline">
      <h2>
        Baseline <Synthetic />
      </h2>
      <p className="legend">
        The numbers on this screen come from a simulation, not from production.
        They help judge a threshold; they must not set an SLO on their own.
      </p>
      {slis.state === "loading" && <p>Loading the SLIs…</p>}
      {slis.state === "error" && <Problem error={slis.error} />}
      {slis.state === "ready" && approved.length === 0 && (
        <p>
          No approved SLIs yet. Approve the SLI stage, then run a baseline here.
        </p>
      )}
      {approved.length > 0 && (
        <form
          aria-label="Run a baseline"
          onSubmit={(e) => {
            e.preventDefault();
            void start();
          }}
        >
          <label>
            SLI
            <select value={chosen} onChange={(e) => setSliId(e.target.value)}>
              {approved.map((s) => (
                <option key={s.sli.id} value={s.sli.id}>
                  {s.sli.name}
                </option>
              ))}
            </select>
          </label>
          <label>
            Requests per second
            <input
              type="number"
              min={1}
              max={500}
              step={1}
              value={rate}
              onChange={(e) => setRate(e.target.value)}
            />
          </label>
          <label>
            Duration in seconds
            <input
              type="number"
              min={1}
              step={1}
              value={seconds}
              onChange={(e) => setSeconds(e.target.value)}
            />
          </label>
          <button type="submit" disabled={sim?.status === "running"}>
            Run baseline
          </button>
        </form>
      )}
      {error && <Problem error={error} />}
      {sim?.status === "running" && (
        <p role="status">Running… the report appears when the run ends.</p>
      )}
      {sim && (sim.status === "failed" || sim.status === "aborted") && (
        <p role="alert" className="problem">
          The simulation {sim.status === "aborted" ? "was stopped" : "failed"}:{" "}
          {sim.failure_reason ?? "no reason was given"}
        </p>
      )}
      {sim?.status === "done" && (
        <Report
          sim={sim}
          sliName={
            approved.find((s) => s.sli.id === sim.sli_id)?.sli.name ??
            sim.sli_id
          }
        />
      )}
    </section>
  );
}
