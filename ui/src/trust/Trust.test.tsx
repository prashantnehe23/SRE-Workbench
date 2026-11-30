// S13.10: the shared trust, evidence and computed-value components, and their styling in both themes.
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import css from "../App.css?raw";
import tokenCss from "../tokens.css?raw";
import { Computed, EvidenceChips, TRUST_TEXT, TrustState, factFrame } from "./Trust";
import type { TrustStatus } from "./Trust";

afterEach(cleanup);

const STATES: TrustStatus[] = ["proposed", "verified", "approved", "rejected"];

/** The declarations of the rules whose selector contains `needle`, from one block of the CSS. */
function rulesFor(text: string, needle: string): string {
  return [...text.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
    .filter((m) => (m[1] ?? "").includes(needle))
    .map((m) => m[2] ?? "")
    .join(";");
}

/** The custom properties defined in a block whose selector matches. */
function tokens(block: RegExp): Set<string> {
  const m = tokenCss.match(block);
  if (!m) throw new Error(`no block ${block}`);
  return new Set([...m[0].matchAll(/(--[a-z0-9-]+)\s*:/g)].map((x) => x[1] ?? ""));
}

describe("TrustState", () => {
  it.each(STATES)("shows the %s label in its text and names it for assistive tech", (status) => {
    render(<TrustState status={status} />);
    const badge = screen.getByRole("status");
    expect(badge.getAttribute("data-trust")).toBe(status);
    expect(badge.getAttribute("aria-label")).toContain(TRUST_TEXT[status].label);
    const lit = badge.querySelector(".trust-step.on");
    expect(lit?.textContent).toBe(TRUST_TEXT[status].label);
  });

  it("lights exactly one step", () => {
    for (const status of STATES) {
      const { container, unmount } = render(<TrustState status={status} />);
      expect(container.querySelectorAll(".trust-step.on")).toHaveLength(1);
      unmount();
    }
  });
});

describe("EvidenceChips", () => {
  it("shows one chip per source, de-duplicated, in a fixed order", () => {
    const { container } = render(<EvidenceChips sources={["llm", "code", "trace", "code"]} />);
    const chips = [...container.querySelectorAll(".ev")].map((c) => c.getAttribute("data-source"));
    expect(chips).toEqual(["trace", "code", "llm"]);
    expect(screen.getByLabelText("Evidence from trace, code, model")).toBeTruthy();
  });
});

describe("Computed", () => {
  it("labels the value as computed and carries no trust state", () => {
    const { container } = render(
      <div {...factFrame("proposed")}>
        <Computed>0.82</Computed>
      </div>,
    );
    const value = container.querySelector(".computed");
    expect(value?.textContent).toBe("0.82computed");
    expect(value?.hasAttribute("data-trust")).toBe(false);
  });
});

describe("styling (both themes)", () => {
  const light = tokens(/:root\s*\{[^}]*\}/);

  const darkMedia = tokens(/:root:not\(\[data-theme="light"\]\)\s*\{[^}]*\}/);
  const darkForced = tokens(/:root\[data-theme="dark"\]\s*\{[^}]*\}/);

  it("defines every light token again for both dark selectors", () => {
    for (const t of light) {
      expect(darkMedia.has(t), `${t} in the dark media block`).toBe(true);
      expect(darkForced.has(t), `${t} in the forced dark block`).toBe(true);
    }
  });

  it("draws proposed facts with a distinct outline from tokens only", () => {
    const proposed = rulesFor(css, '.fact[data-trust="proposed"]');
    expect(proposed).toMatch(/dashed var\(--ai\)/);
    expect(proposed).toMatch(/background: var\(--ai-soft\)/);
    expect(proposed).not.toMatch(/#[0-9a-f]{3,6}/i);
    for (const t of ["--ai", "--ai-soft"]) {
      expect(light.has(t) && darkMedia.has(t) && darkForced.has(t), t).toBe(true);
    }
  });

  it("keeps the model's styling off computed values", () => {
    // Rules for the computed value itself (`.computed`, `.computed-tag`), not for cells around it.
    const computed = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
      .filter((m) => (m[1] ?? "").trim().startsWith(".computed"))
      .map((m) => m[2] ?? "")
      .join(";");
    expect(computed).not.toMatch(/--ai/);
    expect(computed).not.toMatch(/dashed/);
    expect(computed).toMatch(/background: var\(--surface\)/);
    // A proposed table row tints its cells, but not a cell that holds a computed value.
    expect(css).toMatch(/tr\.fact\[data-trust="proposed"\] > td:not\(\.computed-cell\)/);
    expect(css).not.toMatch(/tr\.fact\[data-trust="proposed"\] > td \{/);
    // The general frame (outline and tint) is for non-table facts only, so a proposed row's tint
    // cannot show through the computed cells; rows are styled per cell, above.
    expect(rulesFor(css, '.fact[data-trust="proposed"]:not(tr)')).toMatch(/dashed var\(--ai\)/);
    expect(css).not.toMatch(/(^|\})\s*\.fact\[data-trust="proposed"\]\s*\{/);
  });
});

describe("one language everywhere", () => {
  // The screens' own sources, not their tests.
  const sources = import.meta.glob("../**/*.tsx", { query: "?raw", import: "default", eager: true }) as Record<string, string>;
  const screens = Object.entries(sources).filter(([path]) => !path.includes(".test.") && !path.startsWith("../trust/"));

  it("finds the screens", () => {
    expect(screens.length).toBeGreaterThan(8);
  });

  it("no screen draws a fact's trust state or source its own way", () => {
    for (const [path, text] of screens) {
      expect(text, path).not.toMatch(/data-status=\{[^}]*envelope/);
      // A source printed as bare text (`{x.envelope.source}</span>`), not through the shared chip.
      expect(text, path).not.toMatch(/\{[\w.]*envelope\.source\}\s*</);
      expect(text, path).not.toMatch(/statusLabel\(/);
    }
  });

  it("every screen that shows a fact's envelope uses the shared trust component", () => {
    for (const [path, text] of screens) {
      // It reads a status only to offer approved SLIs in a selector; it shows no fact's state.
      const selectorsOnly = ["../baseline/BaselineScreen.tsx"];
      if (/envelope\.status/.test(text) && !selectorsOnly.includes(path)) {
        expect(text, path).toMatch(/TrustState|FactBadges/);
      }
    }
  });
});
