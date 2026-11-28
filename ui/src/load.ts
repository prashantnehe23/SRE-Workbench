// Loading data from the API for a screen: a small hook and a helper that turns an error response
// into a typed error. Shared by every screen.
import { useEffect, useState } from "react";
import type { ApiError } from "./api/types";

export type Load<T> = { state: "loading" } | { state: "ready"; value: T } | { state: "error"; error: ApiError };

export function asApiError(error: unknown, fallback: string): ApiError {
  if (error && typeof error === "object" && "code" in error && "message" in error) {
    return error as ApiError;
  }
  return { code: "request_failed", message: fallback, detail: null };
}

export function useLoad<T>(key: string | null, load: () => Promise<T>): Load<T> {
  const [result, setResult] = useState<{ key: string | null; load: Load<T> }>({ key, load: { state: "loading" } });
  useEffect(() => {
    if (key === null) return;
    let current = true;
    load().then(
      (value) => current && setResult({ key, load: { state: "ready", value } }),
      (error: unknown) =>
        current && setResult({ key, load: { state: "error", error: asApiError(error, "The request failed.") } }),
    );
    return () => {
      current = false;
    };
    // `load` is rebuilt every render; the key says when the data is really different.
  }, [key]);
  return result.key === key ? result.load : { state: "loading" };
}

/** Run an API call and turn an error response into a thrown, typed error. */
export async function ok<T>(call: Promise<{ data?: T; error?: unknown; response: Response }>): Promise<T> {
  const { data, error, response } = await call;
  if (data !== undefined && response.ok) return data;
  throw asApiError(error, `The server answered ${response.status}.`);
}
