// Test support: mock API responses come from the examples in api/openapi.yaml, so the UI tests
// use exactly the data shapes the contract promises.
import { vi } from "vitest";
import { parse } from "yaml";
import contractText from "../../../api/openapi.yaml?raw";

type Json = Record<string, unknown>;
const doc = parse(contractText) as Json;

function jsonExample(response: Json | undefined): Json {
  const content = response?.content as Record<string, Json> | undefined;
  const example = content?.["application/json"]?.example;
  if (!example) throw new Error("the contract has no JSON example here");
  return structuredClone(example as Json);
}

/** The `example` of an operation's response (default status 200). */
export function example(operationId: string, status = "200"): Json {
  const paths = doc.paths as Record<string, Record<string, Json>>;
  for (const item of Object.values(paths)) {
    for (const op of Object.values(item)) {
      if (op && typeof op === "object" && op.operationId === operationId) {
        return jsonExample((op.responses as Record<string, Json>)[status]);
      }
    }
  }
  throw new Error(`no example for ${operationId} ${status}`);
}

export function errorExample(): Json {
  return jsonExample(((doc.components as Json).responses as Record<string, Json>).Error);
}

export interface MockApi {
  /** Every request made, as `METHOD /path`. */
  calls: string[];
  /** The JSON body of each request that had one, keyed like `calls`, in order. */
  bodies: { call: string; body: unknown }[];
}

type Handler = (url: URL, method: string) => { status: number; body: unknown } | undefined;

/** Replace `fetch` with a stub that answers from `handler`; unknown requests are a test failure. */
export function mockApi(handler: Handler): MockApi {
  const api: MockApi = { calls: [], bodies: [] };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: Request | string) => {
      const request = typeof input === "string" ? new Request(input) : input;
      const url = new URL(request.url);
      api.calls.push(`${request.method} ${url.pathname}`);
      const text = await request.clone().text();
      if (text) api.bodies.push({ call: `${request.method} ${url.pathname}`, body: JSON.parse(text) as unknown });
      // The gate card (S13.2) is on every step page: unless a test says otherwise, it reads the
      // contract's example gates.
      const answer =
        handler(url, request.method) ??
        (request.method === "GET" && /^\/api\/projects\/[^/]+\/steps$/.test(url.pathname)
          ? { status: 200, body: example("listSteps") }
          : request.method === "GET" && /^\/api\/projects\/[^/]+\/service-map$/.test(url.pathname)
            ? { status: 200, body: example("getServiceMap") }
            : undefined);
      if (!answer) throw new Error(`unexpected request ${request.method} ${url.pathname}`);
      return new Response(JSON.stringify(answer.body), {
        status: answer.status,
        headers: { "content-type": "application/json" },
      });
    }),
  );
  return api;
}

/** Two projects: p1 has no synthetic data, p2 has. Stage statuses can differ per project. */
export function twoProjectsApi(stageStatuses?: Record<string, string[]>): MockApi {
  const projects = example("listProjects") as { projects: Json[] };
  const first = projects.projects[0] ?? {};
  projects.projects = [
    { ...first, id: "p1", name: "Checkout demo", contains_synthetic_data: false },
    { ...first, id: "p2", name: "Payments demo", contains_synthetic_data: true },
  ];
  return mockApi((url) => {
    if (url.pathname === "/api/projects") return { status: 200, body: projects };
    // These tests set stage statuses of their own; the contract's example gates would contradict
    // them, so no gate is known and the menu shows what the stages say (S13.2).
    if (/^\/api\/projects\/[^/]+\/steps$/.test(url.pathname)) return { status: 200, body: { steps: [] } };
    // The top bar names the journey in focus (S13.1).
    if (/^\/api\/projects\/[^/]+\/journey$/.test(url.pathname)) return { status: 200, body: example("getJourney") };
    const match = url.pathname.match(/^\/api\/projects\/([^/]+)\/stages$/);
    if (match) {
      const list = example("listStages") as { stages: Json[] };
      const statuses = stageStatuses?.[match[1] ?? ""];
      if (statuses) list.stages.forEach((s, i) => (s.status = statuses[i] ?? "pending"));
      return { status: 200, body: list };
    }
    return undefined;
  });
}

/** The contract's gates (S13.2) with `step` waiting for approval and nothing blocking it, every
 *  step before it passed; or, with `passed`, that step's gate passed too. */
export function gatesFor(step: string, passed = false): Json {
  const list = example("listSteps") as { steps: Json[] };
  const i = list.steps.findIndex((g) => g.step === step);
  list.steps.forEach((g, k) => {
    if (k < i || (k === i && passed)) Object.assign(g, { awaiting: [], remaining: [], passed: true, approvable: false, blockers: [] });
    else if (k === i) Object.assign(g, { awaiting: [(g.stages as string[])[0]], remaining: [], passed: false, approvable: true, blockers: [] });
  });
  return list;
}
