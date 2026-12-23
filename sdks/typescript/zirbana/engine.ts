#!/usr/bin/env node
import { spawn } from 'node:child_process';
import type { ChildProcess, ChildProcessWithoutNullStreams, SpawnOptions, SpawnOptionsWithoutStdio } from 'node:child_process';
import { extname } from 'node:path';
import { text } from 'node:stream/consumers';
import { executable } from './kernel.ts';

// --- [MODELS] --------------------------------------------------------------------------

export interface Output {
    readonly status: number | null;
    readonly signal: NodeJS.Signals | null;
    readonly stdout: string;
    readonly stderr: string;
}

export class Engine {
    readonly #directory: string | URL | undefined;
    readonly #environment: NodeJS.ProcessEnv | undefined;
    readonly #executable: string | undefined;

    constructor(options: { readonly directory?: string | URL; readonly environment?: NodeJS.ProcessEnv; readonly executable?: string } = {}) {
        this.#directory = options.directory;
        this.#environment = options.environment === undefined ? undefined : { ...options.environment };
        this.#executable = options.executable;
    }

    get path(): string {
        return this.#executable ?? executable();
    }

    start(args: readonly string[], options?: Omit<SpawnOptionsWithoutStdio, 'cwd' | 'env' | 'shell'>): ChildProcessWithoutNullStreams;
    start(args: readonly string[], options: Omit<SpawnOptions, 'cwd' | 'env' | 'shell'>): ChildProcess;
    start(args: readonly string[], options: Omit<SpawnOptions, 'cwd' | 'env' | 'shell'> = {}): ChildProcess {
        return spawn(this.path, args, {
            ...options,
            cwd: this.#directory,
            env: environment(this.#environment),
            shell: false,
        });
    }

    async run(args: readonly string[], options: Pick<SpawnOptions, 'signal' | 'killSignal' | 'timeout'> = {}): Promise<Output> {
        const child = this.start(args, options);
        const exit = new Promise<Pick<Output, 'status' | 'signal'>>((resolve, reject) => {
            let failure: Error | undefined;
            child.on('error', (cause) => { failure ??= cause; });
            child.once('close', (status, signal) => {
                if (failure === undefined) resolve({ status, signal });
                else reject(failure);
            });
        });
        child.stdin.end();
        const [result, stdout, stderr] = await Promise.all([exit, text(child.stdout), text(child.stderr)]);
        return { ...result, stdout, stderr };
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const environment = (values?: NodeJS.ProcessEnv): NodeJS.ProcessEnv => ({
    ...process.env,
    ...values,
    ZIRBANA_RUNNER: values?.['ZIRBANA_RUNNER'] ?? process.env['ZIRBANA_RUNNER'] ??
        new URL(`definition${extname(import.meta.filename)}`, import.meta.url).href,
});

// --- [COMPOSITION] ---------------------------------------------------------------------

if (import.meta.main) {
    try {
        const binary = executable();
        if (process.execve === undefined) throw new Error(`Cannot replace the launcher with ${binary} on ${process.platform}`);
        process.execve(binary, [binary, ...process.argv.slice(2)], environment());
    } catch (error) {
        console.error('error:', error instanceof Error ? error.message : error);
        process.exitCode = 69;
    }
}
