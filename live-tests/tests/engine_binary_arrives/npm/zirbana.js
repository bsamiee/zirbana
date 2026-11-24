#!/usr/bin/env node
// Starts the engine binary of this computer's platform package, passing arguments, standard streams, and exit status through.
import { spawnSync } from "node:child_process";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";

const platform = `@zirbana/cli-${process.platform}-${process.arch}`;
let folder;
try {
  folder = dirname(createRequire(import.meta.url).resolve(`${platform}/package.json`));
} catch {
  console.error(`zirbana: ${platform} is not installed, and this computer's engine arrives in it`);
  process.exit(69);
}
const engine = spawnSync(join(folder, "zirbana"), process.argv.slice(2), { stdio: "inherit" });
if (engine.error) {
  console.error(`zirbana: could not start the engine: ${engine.error.message}`);
  process.exit(69);
}
if (engine.signal) process.kill(process.pid, engine.signal);
process.exit(engine.status ?? 1);
