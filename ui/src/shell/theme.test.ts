// S13.1: light and dark themes come from design tokens only. Every colour is a token in
// `tokens.css`; no other file sets a literal colour, and every token used is defined in both themes.
import { describe, expect, it } from "vitest";
import tokens from "../tokens.css?raw";

const sources = import.meta.glob("../**/*.{css,ts,tsx}", { query: "?raw", import: "default", eager: true }) as Record<
  string,
  string
>;
const code = Object.entries(sources).filter(([path]) => !/\.test\.tsx?$/.test(path) && !path.startsWith("../test-support/"));

/** The custom properties a block defines. */
function defined(block: RegExp): Set<string> {
  const m = tokens.match(block);
  if (!m) throw new Error(`tokens.css has no block ${block}`);
  return new Set([...m[0].matchAll(/(--[a-z0-9-]+)\s*:/g)].map((x) => x[1] ?? ""));
}
const light = defined(/:root\s*\{[^}]*\}/);
const darkSystem = defined(/:root:not\(\[data-theme="light"\]\)\s*\{[^}]*\}/);
const darkForced = defined(/:root\[data-theme="dark"\]\s*\{[^}]*\}/);

describe("design tokens", () => {
  it("reads the sources (sanity)", () => {
    expect(code.length).toBeGreaterThan(20);
    expect(code.some(([p]) => p === "../tokens.css")).toBe(true);
    expect(light.size).toBeGreaterThan(20);
  });

  it("defines every token for the light theme and again for both ways of choosing dark", () => {
    expect([...light].filter((t) => !darkSystem.has(t))).toEqual([]);
    expect([...light].filter((t) => !darkForced.has(t))).toEqual([]);
    expect([...darkSystem].filter((t) => !light.has(t))).toEqual([]);
    expect(tokens).toMatch(/@media \(prefers-color-scheme: dark\)\s*\{\s*:root:not\(\[data-theme="light"\]\)/);
  });

  it("puts no literal colour outside the token file", () => {
    const literal = /#[0-9a-fA-F]{3,8}\b|\brgba?\(|\bhsla?\(/;
    for (const [path, text] of code) {
      if (path === "../tokens.css") continue;
      const lines = text.split("\n").filter((l) => literal.test(l));
      expect(lines, path).toEqual([]);
    }
  });

  it("uses only tokens that exist", () => {
    for (const [path, text] of code) {
      for (const m of text.matchAll(/var\((--[a-z0-9-]+)/g)) {
        expect(light.has(m[1] ?? ""), `${path} uses ${m[1]}`).toBe(true);
      }
    }
  });
});
