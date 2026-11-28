// The API client: a typed fetch wrapper over the types generated from api/openapi.yaml.
// All calls to the server go through this; there is no hand-written request code.
import createClient from "openapi-fetch";
import type { paths } from "./schema";

export type ApiClient = ReturnType<typeof createApiClient>;

export function createApiClient() {
  return createClient<paths>({
    baseUrl: window.location.origin,
    // Look `fetch` up at call time so tests can replace it.
    fetch: (request) => globalThis.fetch(request),
  });
}
