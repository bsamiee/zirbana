import { spawn } from 'node:child_process';
import type { ChildProcess, SpawnOptions, StdioOptions, StdioPipe } from 'node:child_process';
import { addAbortListener, errorMonitor, once } from 'node:events';
import type { Readable, Writable } from 'node:stream';
import { text } from 'node:stream/consumers';
import { setImmediate } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import manifest from '#manifest' with { type: 'json' };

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

type Piped<Setting, Stream> = Setting extends StdioPipe ? Stream : null;

type Place<Stdio, Index extends number> = Stdio extends readonly unknown[] ? Stdio[Index] : Stdio;

/** A started command. Each stream that is no pipe to this program is `null`. */
export interface Child<Stdio extends StdioOptions = 'pipe'> extends ChildProcess {
    stdin: Piped<Place<Stdio, 0>, Writable>;
    stdout: Piped<Place<Stdio, 1>, Readable>;
    stderr: Piped<Place<Stdio, 2>, Readable>;
}

/** The engine, and the folder and environment its commands start in. */
export class Engine {
    readonly directory: string | URL | undefined;
    readonly environment: Readonly<NodeJS.ProcessEnv>;
    readonly #executable: string | undefined;

    constructor({ directory, environment, executable }: EngineOptions = {}) {
        this.directory = directory;
        this.environment = { ZIRBANA_EVALUATOR: import.meta.resolve(`${manifest.name}/evaluation`), ...environment };
        this.#executable = executable;
    }

    /** Path of the engine its commands run. Throws when none is installed for this platform. */
    get executable(): string {
        return this.#executable ?? installed(manifest);
    }

    /** Starts a command and returns its process, for logs and for commands that need a terminal. */
    start<const Stdio extends StdioOptions = 'pipe'>(args: readonly string[], options: StartOptions<Stdio> = {}): Child<Stdio> {
        const { directory, environment, executable } = this;
        const child = spawn(executable, args, { ...options, cwd: directory, env: { ...process.env, ...environment } });
        child.once(errorMonitor, (error: Error) => {
            error.message += child.pid === undefined && directory !== undefined ? ` in ${directory}` : '';
        });
        return child as Child<Stdio>;
    }

    /** Runs a command without input to its end and returns what it wrote, whatever its exit status. */
    async run(args: readonly string[], { signal, timeout }: RunOptions = {}): Promise<Output> {
        const deadline = timeout === undefined ? undefined : AbortSignal.timeout(timeout);
        const stopped = AbortSignal.any([signal, deadline].filter((given) => given !== undefined));
        signal?.throwIfAborted();
        const child = this.start(args, { stdio: ['ignore', 'pipe', 'pipe'] });
        const written = Promise.all([text(child.stdout), text(child.stderr)]);
        using _stopping = addAbortListener(stopped, () => { child.kill(); });
        const [status, ended] = await once(child, 'exit');
        await setImmediate().then(() => setImmediate());
        using _closing = addAbortListener(stopped, () => { for (const output of [child.stdout, child.stderr]) output.push(null); });
        const [stdout, stderr] = await written;
        signal?.throwIfAborted();
        return { status, signal: ended, timedOut: deadline?.aborted ?? false, stdout, stderr };
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const installed = ({ name, optionalDependencies }: { readonly name: string; readonly optionalDependencies?: Readonly<Record<string, string>> }): string => {
    const platform = `${process.platform}-${process.arch}`;
    const engine = `@${name}/cli-${platform}`;
    try {
        return fileURLToPath(import.meta.resolve(`${engine}/${name}`));
    } catch (cause) {
        if (optionalDependencies === undefined) return name;
        throw new Error(
            engine in optionalDependencies
                ? `The ${name} engine for ${platform} is not installed. Install ${name} on this platform with optional dependencies, which include ${engine}`
                : `${name} has no engine for ${platform}. Its engines are ${Object.keys(optionalDependencies).join(', ')}`,
            { cause },
        );
    }
};
