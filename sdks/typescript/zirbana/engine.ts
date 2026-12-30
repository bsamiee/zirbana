import { type ChildProcessByStdio, spawn, type SpawnOptions, type StdioOptions, type StdioPipe } from 'node:child_process';
import { addAbortListener, once } from 'node:events';
import { realpathSync } from 'node:fs';
import { Readable, type Writable } from 'node:stream';
import { text } from 'node:stream/consumers';
import { pipeline } from 'node:stream/promises';
import { setImmediate } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { decode, encode } from '#exchange';
import type { Backend, OperationResult, Operations, Progress, SuggestedCall } from '#operations';
import { findRun, isResult, OperationError, readProgress } from '#reply';
import manifest from 'zirbana/package.json' with { type: 'json' };

// --- [TYPES] ---------------------------------------------------------------------------

type Invocation = {
    [Name in keyof Operations]: [name: Name, input: Operations[Name]['input'], options?: OperationOptions | undefined];
}[keyof Operations];

/** The call that a failure states as `next`. */
type Suggestion = [next: SuggestedCall, options?: OperationOptions | undefined];

type Piped<Stdio, Place extends 0 | 1 | 2, Stream> = (Stdio extends readonly unknown[] ? Stdio[Place] : Stdio) extends StdioPipe ? Stream : null;

type Child<Stdio extends StdioOptions = 'pipe'> = ChildProcessByStdio<Piped<Stdio, 0, Writable>, Piped<Stdio, 1, Readable>, Piped<Stdio, 2, Readable>>;

interface EngineOptions {
    /** Folder its commands start in, this program's own when omitted. */
    readonly directory?: string | URL | undefined;
    /** Variables its commands get beyond this program's own. A variable set to `undefined` is withheld from them. */
    readonly environment?: Readonly<NodeJS.ProcessEnv> | undefined;
    /** Path of another engine, or its name on `PATH`. The engine installed for this platform when omitted. */
    readonly executable?: string | undefined;
}

interface StartOptions<Stdio extends StdioOptions = 'pipe'> extends Pick<SpawnOptions, 'detached' | 'killSignal' | 'signal' | 'timeout'> {
    /** Where the streams go. Each is a pipe to this program when omitted, and `'inherit'` gives the command this program's terminal. */
    readonly stdio?: Stdio | undefined;
}

interface RunOptions {
    readonly signal?: AbortSignal | undefined;
    /** Milliseconds after which the engine is asked to stop. */
    readonly timeout?: number | undefined;
}

interface OperationOptions extends RunOptions {
    /** Compiled definition to use in place of the one in `directory`, as the operation `config` returns it. */
    readonly definition?: Backend | undefined;
    readonly onProgress?: ((progress: Progress) => void | Promise<void>) | undefined;
}

interface Output {
    /** Exit status, or `null` when a signal ended the engine. */
    readonly status: number | null;
    readonly signal: NodeJS.Signals | null;
    /** Whether `timeout` passed before the command was done, whatever status the engine stopped with. */
    readonly timedOut: boolean;
    readonly stdout: string;
    readonly stderr: string;
}

/** The engine, and the folder and environment its commands start in. */
class Engine {
    readonly directory: string | URL;
    readonly environment: Readonly<NodeJS.ProcessEnv>;
    readonly #executable: string | undefined;

    constructor({ directory = '.', environment, executable }: EngineOptions = {}) {
        this.directory = directory;
        this.environment = { ZIRBANA_EVALUATOR: import.meta.resolve('#evaluation'), ...environment };
        this.#executable = executable;
    }

    /** Path of the engine its commands run. Throws when none is installed for this platform. */
    get executable(): string {
        if (this.#executable !== undefined) return this.#executable;
        const { name, optionalDependencies } = manifest;
        if (!('version' in manifest)) return name;
        const engine = `@${name}/cli-${process.platform}-${process.arch}`;
        try {
            return fileURLToPath(import.meta.resolve(`${engine}/${name}`));
        } catch (cause) {
            throw new Error(`${engine} is not installed. The engines of ${name} are its optional dependencies: ${Object.keys(optionalDependencies).join(', ')}`, { cause });
        }
    }

    /** Starts a command and returns its process, for logs and for commands that need a terminal. */
    start<const Stdio extends StdioOptions = 'pipe'>(args: readonly string[], options: StartOptions<Stdio> = {}): Child<Stdio> {
        return spawn(this.executable, args, { ...options, cwd: realpathSync.native(this.directory), env: { ...process.env, ...this.environment } }) as Child<Stdio>;
    }

    /** Runs a command without input and returns what it wrote, with `timedOut` set if its time expired. */
    async run(args: readonly string[], { signal, timeout }: RunOptions = {}): Promise<Output> {
        signal?.throwIfAborted();
        const child = this.start(args, { stdio: ['ignore', 'pipe', 'pipe'], timeout });
        using _stopping = signal && addAbortListener(signal, () => { child.kill(); });
        await once(child, 'spawn');
        const stdout = collectOutput(child.stdout);
        const stderr = collectOutput(child.stderr);
        await once(child, 'exit');
        await setImmediate();
        await setImmediate();
        child.stdout.destroy();
        child.stderr.destroy();
        signal?.throwIfAborted();
        return { status: child.exitCode, signal: child.signalCode, timedOut: child.killed, stdout: stdout.join(''), stderr: stderr.join('') };
    }

    /** Calls an operation and returns its result or its failure. */
    invoke<Call extends Invocation>(...args: Call): Promise<OperationResult<Operations[Call[0]]['output']>>;
    /** Makes the call that a failure suggests as `next`, as the engine stated it. */
    invoke(next: SuggestedCall, options?: OperationOptions): Promise<OperationResult<unknown>>;
    async invoke(...args: Invocation | Suggestion): Promise<OperationResult<unknown>> {
        const [name, input, { signal, timeout, definition, onProgress } = {}]: readonly [name: keyof Operations, input: unknown, options?: OperationOptions | undefined] =
            typeof args[0] === 'string' ? args : [args[0].name, args[0].arguments, args[1]];
        signal?.throwIfAborted();
        const request = [input, definition].filter((value) => value !== undefined).map((value) => encode(value)).join('\n');
        const child = this.start(['--progress', onProgress === undefined ? 'none' : 'json', 'internal', 'operation', name], { timeout });
        const ended = once(child, 'close');
        using _stopping = signal && addAbortListener(signal, () => { child.kill(); });
        const response = text(child.stdout);
        const progress = readProgress(child.stderr, findRun(args), onProgress);
        const sent = pipeline(Readable.from([request]), child.stdin).catch((error: unknown) => error);
        const [output, { diagnostics, follow }, , interrupted] = await Promise.all([response, progress, ended, sent]).catch(async (error: unknown) => {
            child.kill();
            child.stderr.resume();
            await ended.catch(() => {});
            throw error;
        });
        try {
            const reply = decode(output);
            if (isResult(reply)) return reply;
            throw new SyntaxError('Incomplete operation result');
        } catch (cause) {
            signal?.throwIfAborted();
            throw new OperationError(name, child, diagnostics, follow, interrupted === undefined ? cause : new AggregateError([interrupted, cause]));
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const collectOutput = (stream: Readable): readonly string[] => {
    const chunks: string[] = [];
    stream.setEncoding('utf8').on('data', (chunk: string) => { chunks.push(chunk); });
    return chunks;
};

// --- [EXPORTS] -------------------------------------------------------------------------

export { type Child, Engine, type EngineOptions, type Invocation, OperationError, type OperationOptions, type Output, type RunOptions, type StartOptions, type Suggestion };
