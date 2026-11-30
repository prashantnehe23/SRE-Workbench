import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createApiClient } from "../api/client";
import { mockApi } from "../test-support/contract";
import { RunStage } from "./RunStage";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("running topology and code from the UI", () => {
  it("starts the stage and says when it is done", async () => {
    const mock = mockApi((url, method) =>
      url.pathname === "/api/projects/p1/stages/topology/start" && method === "POST"
        ? { status: 202, body: { stage: "topology", run_id: "r", status: "awaiting_approval", failure_reason: null, updated_at: 1 } }
        : undefined,
    );
    const onDone = vi.fn();
    render(<RunStage api={createApiClient()} projectId="p1" stage="topology" label="topology" status="pending" onDone={onDone} />);
    fireEvent.click(screen.getByRole("button", { name: "Run the topology stage" }));
    await waitFor(() => expect(onDone).toHaveBeenCalled());
    expect(mock.calls).toContain("POST /api/projects/p1/stages/topology/start");
  });

  it("shows the server's reason when it cannot run", async () => {
    mockApi(() => ({
      status: 409,
      body: { code: "no_repository", message: "No repository: set WORKBENCH_REPO to the local checkout of the code and restart the server.", detail: null },
    }));
    render(<RunStage api={createApiClient()} projectId="p1" stage="code" label="code" status="pending" onDone={() => undefined} />);
    fireEvent.click(screen.getByRole("button", { name: "Run the code stage" }));
    expect((await screen.findByRole("alert")).textContent).toContain("WORKBENCH_REPO");
  });

  it("is not offered once the stage has run", () => {
    mockApi(() => undefined);
    render(<RunStage api={createApiClient()} projectId="p1" stage="code" label="code" status="approved" onDone={() => undefined} />);
    expect(screen.queryByRole("button")).toBeNull();
  });
});
