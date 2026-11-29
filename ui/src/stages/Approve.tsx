import { useState } from "react";
import type { ApiClient } from "../api/client";
import type { ApiError, Stage } from "../api/types";
import { asApiError, ok } from "../load";

/** The approval gate (R4): a named person approves a stage, which approves what it produced. */
export function Approve({
  api,
  projectId,
  stage,
  label,
  consequence,
  onDone,
}: {
  api: ApiClient;
  projectId: string;
  stage: Stage;
  /** How the stage reads in a sentence, for example "service view". */
  label: string;
  consequence: string;
  onDone: () => void;
}) {
  const [name, setName] = useState("");
  const [role, setRole] = useState<"sre" | "development" | "business">("sre");
  const [comment, setComment] = useState("");
  const [error, setError] = useState<ApiError | null>(null);
  const approve = async () => {
    setError(null);
    try {
      await ok(
        api.POST("/api/projects/{projectId}/stages/{stage}/approve", {
          params: { path: { projectId, stage } },
          body: { approver_name: name, approver_role: role, comment: comment.trim() || null },
        }),
      );
      onDone();
    } catch (e) {
      setError(asApiError(e, "The stage could not be approved."));
    }
  };
  return (
    <form
      aria-label={`Approve the ${label}`}
      onSubmit={(e) => {
        e.preventDefault();
        void approve();
      }}
    >
      <h3>Approve</h3>
      <p className="muted">{consequence}</p>
      <label>
        Approver name
        <input value={name} onChange={(e) => setName(e.target.value)} />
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
      <button type="submit" disabled={!name.trim()}>
        Approve {label}
      </button>
      {error && (
        <p role="alert" className="problem">
          <strong>{error.code}</strong>: {error.message}
        </p>
      )}
    </form>
  );
}
