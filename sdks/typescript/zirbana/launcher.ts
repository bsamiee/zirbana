#!/usr/bin/env node
import { Engine } from './engine.ts';

// --- [ENTRY_POINTS] --------------------------------------------------------------------

try {
    const { executable } = new Engine();
    process.execve?.(executable, [executable, ...process.argv.slice(2)]);
} catch (error) {
    console.error('error:', error instanceof Error ? error.message : error);
    process.exitCode = 69;
}
