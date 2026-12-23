#!/usr/bin/env node
import { Engine } from './engine.ts';

// --- [ENTRY_POINTS] --------------------------------------------------------------------

try {
    const { executable } = new Engine();
    const replace = process.execve ?? (() => { throw new Error(`Cannot launch the engine on ${process.platform}`); });
    replace(executable, [executable, ...process.argv.slice(2)], { ...process.env, ZIRBANA_EVALUATOR: import.meta.resolve('zirbana/evaluation') });
} catch (error) {
    console.error('error:', error instanceof Error ? error.message : error);
    process.exitCode = 69;
}
