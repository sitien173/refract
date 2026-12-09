import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig, type Plugin } from "vite";

const webRoot = fileURLToPath(new URL(".", import.meta.url));
const globalsCssPath = resolve(webRoot, "src/styles/globals.css");
const miniappCssPath = resolve(webRoot, "src/miniapp/miniapp.css");

const GLOBALS_IMPORT_RE = /^@import\s+["']\.\.\/styles\/globals\.css["'];\s*$/m;
const TAILWIND_IMPORT_RE = /^@import\s+["']tailwindcss["'];\s*\r?\n?/m;
const SOURCE_NOT_RE = /^@source\s+not\s+[^;]+;\s*\r?\n?/gm;

// Inline shared tokens and component styles without dashboard-specific @source exclusions
// so the mini app's explicit @source list controls Tailwind scanning.
function inlineSharedGlobals(): Plugin {
  return {
    name: "miniapp-inline-shared-globals",
    enforce: "pre",
    transform(code, id) {
      if (id.startsWith("\0")) return null;
      const cleanId = id.split("?", 1)[0];
      if (resolve(cleanId) !== miniappCssPath) return null;
      if (!GLOBALS_IMPORT_RE.test(code)) return null;
      this.addWatchFile(globalsCssPath);
      const sharedGlobals = readFileSync(globalsCssPath, "utf8").replace(TAILWIND_IMPORT_RE, "").replace(SOURCE_NOT_RE, "");
      return code.replace(GLOBALS_IMPORT_RE, () => sharedGlobals);
    },
  };
}

export default defineConfig({
  root: resolve(webRoot, "miniapp"),
  base: "/miniapp/",
  plugins: [react(), inlineSharedGlobals(), tailwindcss()],
  resolve: { alias: { "@": resolve(webRoot, "src") } },
  build: {
    outDir: resolve(webRoot, "../src/refract/dashboard_static/miniapp"),
    emptyOutDir: true,
    assetsDir: "assets",
  },
});
