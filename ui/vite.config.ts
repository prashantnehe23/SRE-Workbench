import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

export default defineConfig({
  plugins: [react()],
  // The tests read the API contract (`api/openapi.yaml`), which lives next to `ui/`, not inside
  // it. Without this, Vite sometimes refuses the file ("Denied ID ... ?raw") on a first run.
  server: { fs: { allow: [".."] } },
  // The S13.10 styling tests read App.css as text; Vitest blanks CSS unless it is included.
  test: { environment: "jsdom", globals: true, css: { include: [/App\.css/, /tokens\.css/] } },
});
