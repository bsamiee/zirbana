#!/usr/bin/env node
import { Engine } from '#engine';

// --- [ENTRY_POINTS] --------------------------------------------------------------------

try {
    const { environment, executable } = new Engine();
    process.execve?.(executable, [executable, ...process.argv.slice(2)], { ...process.env, ...environment });
} catch (error) {
    console.error('error:', (error as Error).message);
    process.exitCode = 69;
}
