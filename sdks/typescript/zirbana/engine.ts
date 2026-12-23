import { spawn } from 'node:child_process';
import type { ChildProcess, ChildProcessWithoutNullStreams, SpawnOptions, SpawnOptionsWithoutStdio } from 'node:child_process';
import { text } from 'node:stream/consumers';
import { fileURLToPath } from 'node:url';
import manifest from '#manifest' with { type: 'json' };

// --- [TYPES] ---------------------------------------------------------------------------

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
            env: { ...process.env, ...this.#environment },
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

export const executable = (): string =>
    fileURLToPath(import.meta.resolve(`@${manifest.name}/cli-${process.platform}-${process.arch}/${manifest.name}`));
