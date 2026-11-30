// Run a stage from the UI (owner request, 30 Nov 2026): topology and code. The server reads the
// traces and the checkout it was started with (WORKBENCH_TRACES, WORKBENCH_REPO); a refusal is shown
// as the server words it.
import { useState } from "react";
import type { ApiClient } from "../api/client";
import type { ApiError, Stage, StageStatus } from "../api/types";
import { asApiError, ok } from "../load";

export function RunStage({
  api,
  projectId,
  stage,
  label,
  status,
  onDone,
}: {
  api: ApiClient;
  projectId: string;
  stage: Stage;
  label: string;
  status: StageStatus | undefined;
  onDone: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ApiError | null>(null);
  if (status !== "pending" && status !== "failed") return null;
  const run = async () => {
    setError(null);
    setBusy(true);
    try {
      await ok(api.POST("/api/projects/{projectId}/stages/{stage}/start", { params: { path: { projectId, stage } } }));
      onDone();
    } catch (e) {
      setError(asApiError(e, `The ${label} stage could not be started.`));
    } finally {
      setBusy(false);
    }
  };
  return (
    <section aria-label={`Run the ${label} stage`} className="card run-stage">
      <p>
        <button type="button" className="primary" disabled={busy} onClick={() => void run()}>
          {busy ? `Running the ${label} stage…` : `Run the ${label} stage`}
        </button>{" "}
        <span className="muted">
          {status === "failed" ? "The last run failed; run it again. " : ""}
          Reads the traces and the code repository the server was started with.
        </span>
      </p>
      {error && (
        <p role="alert" className="problem">
          <strong>{error.code}</strong>: {error.message}
        </p>
      )}
    </section>
  );
}
