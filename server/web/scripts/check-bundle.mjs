import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const webRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const tempRoot = mkdtempSync(join(tmpdir(), "refract-dashboard-bundle-"));
const vite = join(webRoot, "node_modules/vite/bin/vite.js");

const bundles = [
  {
    name: "Dashboard",
    config: "vite.config.ts",
    committed: resolve(webRoot, "../src/refract/dashboard_static/app"),
    output: join(tempRoot, "app"),
  },
  {
    name: "Mini app",
    config: "vite.miniapp.config.ts",
    committed: resolve(webRoot, "../src/refract/dashboard_static/miniapp"),
    output: join(tempRoot, "miniapp"),
  },
];

function listFiles(root) {
  return readdirSync(root, { recursive: true, withFileTypes: true })
    .filter((entry) => entry.isFile())
    .map((entry) => relative(root, join(entry.parentPath, entry.name)).split("\\").join("/"))
    .sort();
}

function checkBundle({ name, config, committed, output }) {
  const build = spawnSync(process.execPath, [vite, "build", "--config", config, "--outDir", output, "--emptyOutDir"], {
    cwd: webRoot,
    encoding: "utf8",
  });
  if (build.status !== 0) {
    process.stderr.write(build.stdout ?? "");
    process.stderr.write(build.stderr ?? "");
    process.exit(build.status ?? 1);
  }

  const actual = listFiles(output);
  if (!existsSync(committed)) {
    console.error(`Committed ${name.toLowerCase()} bundle is missing.`);
    console.error(`Missing from committed bundle: ${actual.join(", ")}`);
    process.exitCode = 1;
    return;
  }

  const expected = listFiles(committed);
  const missing = expected.filter((file) => !actual.includes(file));
  const added = actual.filter((file) => !expected.includes(file));
  const changed = expected.filter((file) => actual.includes(file) && !readFileSync(join(committed, file)).equals(readFileSync(join(output, file))));
  if (missing.length || added.length || changed.length) {
    console.error(`Committed ${name.toLowerCase()} bundle is stale.`);
    if (missing.length) console.error(`Missing from build: ${missing.join(", ")}`);
    if (added.length) console.error(`Missing from committed bundle: ${added.join(", ")}`);
    if (changed.length) console.error(`Byte differences: ${changed.join(", ")}`);
    process.exitCode = 1;
  } else {
    console.log(`${name} bundle is current (${actual.length} files).`);
  }
}

try {
  for (const bundle of bundles) {
    checkBundle(bundle);
  }
} finally {
  rmSync(tempRoot, { recursive: true, force: true });
}
