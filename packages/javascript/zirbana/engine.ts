#!/usr/bin/env node
import { executable } from './kernel.ts';

// --- [COMPOSITION] ---------------------------------------------------------------------

try {
    const binary = executable();
    if (process.execve === undefined) throw new Error(`${navigator.userAgent} holds no \`process.execve\` to start ${binary}`);
    process.execve(binary, [binary, ...process.argv.slice(2)], { ...process.env, ZIRBANA_RUNNER: import.meta.resolve('zirbana/definition') });
} catch (error) {
    console.error('error:', error instanceof Error ? error.message : error);
    process.exitCode = 69;
}
