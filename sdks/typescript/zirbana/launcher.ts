#!/usr/bin/env node
import { executable } from './engine.ts';

// --- [ENTRY_POINTS] --------------------------------------------------------------------

try {
    const binary = executable();
    if (process.execve === undefined) throw new Error(`Cannot replace the launcher with ${binary} on ${process.platform}`);
    process.execve(binary, [binary, ...process.argv.slice(2)]);
} catch (error) {
    console.error('error:', error instanceof Error ? error.message : error);
    process.exitCode = 69;
}
