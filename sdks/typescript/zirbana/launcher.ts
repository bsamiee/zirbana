#!/usr/bin/env node
import { Engine } from '#/engine';

// --- [ENTRY_POINTS] --------------------------------------------------------------------

try {
    const { environment, executable } = new Engine();
    process.execve?.(executable, [executable, ...process.argv.slice(2)], { ...process.env, ...environment });
} catch (error) {
    console.error('error:', error instanceof Error ? error.message : error);
    process.exitCode = 69;
}
