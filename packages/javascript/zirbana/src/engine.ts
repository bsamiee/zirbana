#!/usr/bin/env node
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
