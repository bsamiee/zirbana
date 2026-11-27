#!/usr/bin/env node
import { engine } from './platform.ts';

// --- [COMPOSITION] ---------------------------------------------------------------------

try {
    const binary = engine();
    process.execve?.(binary, [binary, ...process.argv.slice(2)], { ...process.env, ZIRBANA_RUNNER: import.meta.resolve('zirbana/definition') });
} catch (error) {
    console.error('error:', error instanceof Error ? error.message : error);
    process.exitCode = 69;
}
