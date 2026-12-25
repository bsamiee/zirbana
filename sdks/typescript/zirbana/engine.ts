import { spawn } from 'node:child_process';
import type { ChildProcessByStdio, SpawnOptions, StdioOptions, StdioPipe } from 'node:child_process';
import { addAbortListener, once } from 'node:events';
import { realpathSync } from 'node:fs';
import { createRequire } from 'node:module';
import type { Readable, Writable } from 'node:stream';
import { setImmediate } from 'node:timers/promises';
import manifest from 'zirbana/package.json' with { type: 'json' };

// --- [TYPES] ---------------------------------------------------------------------------

export interface EngineOptions {
    /** Folder its commands start in, this program's own when omitted. */
    readonly directory?: string | URL | undefined;
    /** Variables its commands get beyond this program's own. A variable set to `undefined` is withheld from them. */
    readonly environment?: Readonly<NodeJS.ProcessEnv> | undefined;
    /** Path of another engine, or its name on `PATH`. The engine installed for this platform when omitted. */
    readonly executable?: string | undefined;
}

export interface StartOptions<Stdio extends StdioOptions = 'pipe'> extends Pick<SpawnOptions, 'detached' | 'killSignal' | 'signal' | 'timeout'> {
    /** Where the streams go. Each is a pipe to this program when omitted, and `'inherit'` gives the command this program's terminal. */
    readonly stdio?: Stdio | undefined;
}

export interface RunOptions {
    /** Asks the engine to stop once it aborts. `run` rejects with its reason after the engine has ended. */
    readonly signal?: AbortSignal | undefined;
    /** Milliseconds after which the engine is asked to stop. `run` then returns what it wrote, with `timedOut` set. */
    readonly timeout?: number | undefined;
}

export interface Output {
    /** Exit status, or `null` when a signal ended the engine. */
    readonly status: number | null;
    /** Signal that ended the engine, or `null` when it exited. */
    readonly signal: NodeJS.Signals | null;
    /** Whether `timeout` passed before the command was done, whatever status the engine stopped with. */
    readonly timedOut: boolean;
    /** Standard output, read as UTF-8. */
    readonly stdout: string;
    /** Standard error, read as UTF-8. */
    readonly stderr: string;
}

type Piped<Stdio, Place extends 0 | 1 | 2, Stream> = (Stdio extends readonly unknown[] ? Stdio[Place] : Stdio) extends StdioPipe ? Stream : null;

/** A started command. A stream is `null` where `stdio` gives it no pipe. */
export type Child<Stdio extends StdioOptions = 'pipe'> = ChildProcessByStdio<Piped<Stdio, 0, Writable>, Piped<Stdio, 1, Readable>, Piped<Stdio, 2, Readable>>;

/** The engine, and the folder and environment its commands start in. */
export class Engine {
    readonly directory: string | URL | undefined;
    readonly environment: Readonly<NodeJS.ProcessEnv>;
    readonly #executable: string | undefined;

    constructor({ directory, environment, executable }: EngineOptions = {}) {
        this.directory = directory;
        this.environment = { ZIRBANA_EVALUATOR: import.meta.resolve('#evaluation'), ...environment };
        this.#executable = executable;
    }

    /** Path of the engine its commands run. Throws when none is installed for this platform. */
    get executable(): string {
        return this.#executable ?? installed(manifest);
    }

    /** Starts a command and returns its process, for logs and for commands that need a terminal. */
    start<const Stdio extends StdioOptions = 'pipe'>(args: readonly string[], options: StartOptions<Stdio> = {}): Child<Stdio> {
        const directory = this.directory === undefined ? undefined : realpathSync.native(this.directory);
        return spawn(this.executable, args, { ...options, cwd: directory, env: { ...process.env, ...this.environment } }) as Child<Stdio>;
    }

    /** Runs a command without input until the engine ends, and returns what it wrote, whatever its exit status. */
    async run(args: readonly string[], { signal, timeout }: RunOptions = {}): Promise<Output> {
        signal?.throwIfAborted();
        const child = this.start(args, { stdio: ['ignore', 'pipe', 'pipe'], timeout });
        using _stopping = signal && addAbortListener(signal, () => { child.kill(); });
        await once(child, 'spawn');
        const [stdout, stderr] = [flowing(child.stdout), flowing(child.stderr)];
        await once(child, 'exit');
        await polled();
        child.stdout.destroy();
        child.stderr.destroy();
        signal?.throwIfAborted();
        return { status: child.exitCode, signal: child.signalCode, timedOut: child.killed, stdout: stdout.join(''), stderr: stderr.join('') };
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const flowing = (stream: Readable): readonly string[] => {
    const chunks: string[] = [];
    stream.setEncoding('utf8').on('data', (chunk: string) => { chunks.push(chunk); });
    return chunks;
};

const polled = async (): Promise<void> => {
    await setImmediate();
    await setImmediate();
};

const installed = ({ name, version, optionalDependencies }: { readonly name: string; readonly version?: string; readonly optionalDependencies: object }): string => {
    const engine = `@${name}/cli-${process.platform}-${process.arch}`;
    try {
        return createRequire(import.meta.url).resolve(`${engine}/${name}`);
    } catch (cause) {
        if (version === undefined) return name;
        throw new Error(`${engine} is not installed. The engines of ${name} are its optional dependencies: ${Object.keys(optionalDependencies).join(', ')}`, { cause });
    }
};
