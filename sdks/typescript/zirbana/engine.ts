import { spawn } from 'node:child_process';
import type { ChildProcess, ChildProcessByStdio, ChildProcessWithoutNullStreams, SpawnOptions, SpawnOptionsWithoutStdio, SpawnOptionsWithStdioTuple, StdioNull, StdioPipe } from 'node:child_process';
import type { Readable, Writable } from 'node:stream';
import { text } from 'node:stream/consumers';
import { fileURLToPath } from 'node:url';
import manifest from '#manifest' with { type: 'json' };

// --- [TYPES] ---------------------------------------------------------------------------

export interface EngineOptions {
    readonly directory?: string | URL;
    readonly environment?: NodeJS.ProcessEnv;
    readonly executable?: string;
}

export interface Output {
    readonly status: number | null;
    readonly signal: NodeJS.Signals | null;
    readonly stdout: string;
    readonly stderr: string;
}

type Streams<Options extends SpawnOptions> = Omit<Options, 'cwd' | 'env' | 'shell'>;

export class Engine {
    readonly #options: EngineOptions;

    constructor(options: EngineOptions = {}) {
        this.#options = { ...options, ...(options.environment === undefined ? {} : { environment: { ...options.environment } }) };
    }

    get executable(): string {
        return this.#options.executable ?? fileURLToPath(import.meta.resolve(`@${manifest.name}/cli-${process.platform}-${process.arch}/${manifest.name}`));
    }

    start(args: readonly string[], options?: Streams<SpawnOptionsWithoutStdio>): ChildProcessWithoutNullStreams;
    start(args: readonly string[], options: Streams<SpawnOptionsWithStdioTuple<StdioPipe, StdioPipe, StdioNull>>): ChildProcessByStdio<Writable, Readable, null>;
    start(args: readonly string[], options: Streams<SpawnOptions>): ChildProcess;
    start(args: readonly string[], options: Streams<SpawnOptions> = {}): ChildProcess {
        const { directory, environment } = this.#options;
        return spawn(this.executable, args, {
            ...options,
            cwd: directory,
            env: { ...process.env, ...environment, ZIRBANA_EVALUATOR: import.meta.resolve('zirbana/evaluation') },
            shell: false,
        });
    }

    async run(args: readonly string[], options: Pick<SpawnOptions, 'signal' | 'killSignal' | 'timeout'> = {}): Promise<Output> {
        const child = this.start(args, options);
        const { promise: exit, resolve, reject } = Promise.withResolvers<Pick<Output, 'status' | 'signal'>>();
        let failure: Error | undefined;
        child.on('error', (cause) => { failure ??= cause; });
        child.once('close', (status, signal) => {
            if (failure === undefined) resolve({ status, signal });
            else reject(failure);
        });
        child.stdin.end();
        const [ended, stdout, stderr] = await Promise.all([exit, text(child.stdout), text(child.stderr)]);
        return { ...ended, stdout, stderr };
    }
}
