#!/usr/bin/env node
// The `zirbana` command of the declaring package: it starts the engine binary of this computer's platform package, one of its optional
// dependencies that npm and pnpm install by its `os` and `cpu`, with no install script, passing arguments, standard streams, and exit status
// through, and a signal that ended the engine ends this process alike.

import { spawnSync } from 'node:child_process';
import { engine as found, platform } from './platform.ts';

const binary = found();
if (binary === undefined) {
    console.error(`zirbana: ${platform} is not installed, and this computer's engine arrives in it`);
    process.exit(69);
}
const engine = spawnSync(binary, process.argv.slice(2), { stdio: 'inherit' });
if (engine.error !== undefined) {
    console.error(`zirbana: could not start the engine: ${engine.error.message}`);
    process.exit(69);
}
if (engine.signal !== null) process.kill(process.pid, engine.signal);
process.exit(engine.status ?? 1);
