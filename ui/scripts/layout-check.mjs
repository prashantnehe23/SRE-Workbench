/* global console, process, URL, document, getComputedStyle -- Node script; the page.evaluate callbacks run in the browser. */
// S13.1: the layout in a real browser, which jsdom cannot measure. At a phone width (375 px) the menu
// is a horizontal strip and no page scrolls sideways; at a desktop width the menu is a column on the
// left. Runs against the built UI (`npm run build` first), with API answers taken from the contract's
// examples, all on 127.0.0.1 and offline.
//
// Needs Playwright with Chromium, which is not a project dependency (`npm i -g playwright` and
// `npx playwright install chromium`, or a machine that has them). Without it this check fails; it
// never skips.
import { createServer } from "node:http";
import { readFileSync, existsSync } from "node:fs";
import { createRequire } from "node:module";
import { extname, join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const here = dirname(fileURLToPath(import.meta.url));
const dist = join(here, "..", "dist");
const contract = join(here, "..", "..", "api", "openapi.yaml");

let chromium;
try {
  ({ chromium } = require("playwright"));
} catch {
  console.error("layout check: Playwright is not installed. Install it (npm i -g playwright; npx playwright install chromium) and run again.");
  process.exit(2);
}
if (!existsSync(join(dist, "index.html"))) {
  console.error("layout check: ui/dist is missing; run `npm run build` first.");
  process.exit(2);
}

// The contract's example answers, by GET path pattern.
const { parse } = require("yaml");
const doc = parse(readFileSync(contract, "utf8"));
const gets = [];
for (const [path, item] of Object.entries(doc.paths)) {
  const ex = item.get?.responses?.["200"]?.content?.["application/json"]?.example;
  if (ex) gets.push({ re: new RegExp(`^${path.replace(/\{[^}]+\}/g, "[^/]+")}$`), body: ex });
}
function answer(path) {
  if (path === "/api/projects")
    return { projects: [{ id: "p1", name: "Checkout demo", created_at: 1, contains_synthetic_data: true }] };
  return gets.find((g) => g.re.test(path))?.body;
}

const TYPES = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".svg": "image/svg+xml" };
const server = createServer((req, res) => {
  const path = new URL(req.url, "http://x").pathname;
  if (path.startsWith("/api/")) {
    const body = req.method === "GET" ? answer(path) : undefined;
    res.writeHead(body ? 200 : 404, { "content-type": "application/json" });
    res.end(JSON.stringify(body ?? { code: "not_found", message: "not in the layout fixture", detail: null }));
    return;
  }
  const file = join(dist, path);
  const serve = extname(path) && existsSync(file) ? file : join(dist, "index.html");
  res.writeHead(200, { "content-type": TYPES[extname(serve)] ?? "application/octet-stream" });
  res.end(readFileSync(serve));
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${server.address().port}`;

const PAGES = [
  "/projects/p1",
  "/projects/p1/stages/journey",
  "/projects/p1/ingest",
  "/projects/p1/stages/topology",
  "/projects/p1/stages/code",
  "/projects/p1/stages/service_view",
  "/projects/p1/stages/fmea",
  "/projects/p1/stages/sli",
  "/projects/p1/stages/baseline",
  "/projects/p1/stages/slo",
  "/projects/p1/stages/dashboard",
  "/settings",
];

const failures = [];
const browser = await chromium.launch();
try {
  for (const [width, phone] of [[375, true], [1280, false]]) {
    const page = await browser.newPage({ viewport: { width, height: 800 } });
    for (const path of PAGES) {
      await page.goto(base + path);
      await page.waitForSelector('nav[aria-label="Workbench"]');
      await page.waitForTimeout(150);
      const m = await page.evaluate(() => {
        const nav = document.querySelector('nav[aria-label="Workbench"]');
        const s = getComputedStyle(nav);
        return {
          scroll: document.documentElement.scrollWidth,
          client: document.documentElement.clientWidth,
          direction: s.flexDirection,
          // Every step still shows its state, and every Operate item still says it is not available.
          states: [...nav.querySelectorAll('[role="group"] a .nav-state, [role="group"] .nav-off .nav-state')].map(
            (e) => e.getBoundingClientRect().width > 0 && (e.textContent ?? "").trim().length > 0,
          ),
          soon: [...nav.querySelectorAll(".soon")].map((e) => e.getBoundingClientRect().width > 0 && e.textContent === "Not yet available"),
          navWidth: nav.getBoundingClientRect().width,
          // The innermost elements that stick out to the right, to say what to fix.
          wide: [...document.querySelectorAll("body *")]
            .filter((e) => !e.closest("nav, svg") && e.getBoundingClientRect().right > document.documentElement.clientWidth + 1)
            .filter((e) => ![...e.children].some((c) => c.getBoundingClientRect().right > document.documentElement.clientWidth + 1))
            .slice(0, 3)
            .map((e) => `${e.tagName.toLowerCase()}${e.className ? "." + String(e.className).split(" ")[0] : ""} "${(e.textContent ?? "").trim().slice(0, 24)}"`),
        };
      });
      if (phone) {
        if (m.scroll > m.client) failures.push(`${width}px ${path}: the page scrolls sideways (${m.scroll} > ${m.client}): ${m.wide.join(", ")}`);
        if (m.direction !== "row") failures.push(`${width}px ${path}: the menu is not a horizontal strip (${m.direction})`);
        if (m.states.length < 6 || m.states.includes(false)) failures.push(`${width}px ${path}: a step does not show its state (${m.states})`);
        if (m.soon.length !== 3 || m.soon.includes(false)) failures.push(`${width}px ${path}: an Operate item is not marked not yet available (${m.soon})`);
      } else if (m.direction !== "column" || m.navWidth > 260) {
        failures.push(`${width}px ${path}: the menu is not a column on the left (${m.direction}, ${m.navWidth}px)`);
      }
    }
    await page.close();
  }
} finally {
  await browser.close();
  server.close();
}

if (failures.length) {
  console.error(`layout check failed:\n  ${failures.join("\n  ")}`);
  process.exit(1);
}
console.log(`layout check: ${PAGES.length} pages at 375 px and 1280 px, no sideways scroll, menu strip on a phone`);
