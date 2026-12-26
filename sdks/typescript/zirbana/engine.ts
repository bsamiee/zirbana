import { type ChildProcessByStdio, spawn, type SpawnOptions, type StdioOptions, type StdioPipe } from 'node:child_process';
import { addAbortListener, once } from 'node:events';
import { realpathSync } from 'node:fs';
import { createInterface } from 'node:readline';
import { Readable, type Writable } from 'node:stream';
import { text } from 'node:stream/consumers';
import { pipeline } from 'node:stream/promises';
import { setImmediate } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { decodeInteger, encodeNumber } from '#exchange';
import { PROGRESS_PREFIX, type OperationResult, type Operations, type Progress } from '#operations';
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
    /** The engine stops when aborted. The call rejects with the signal's reason after the engine ends. */
    readonly signal?: AbortSignal | undefined;
    /** Milliseconds after which the engine is asked to stop. */
    readonly timeout?: number | undefined;
}

export interface OperationOptions extends RunOptions {
    readonly onProgress?: ((progress: Progress) => void | Promise<void>) | undefined;
}

export interface Output {
    /** Exit status, or `null` when a signal ended the engine. */
    readonly status: number | null;
    readonly signal: NodeJS.Signals | null;
    /** Whether `timeout` passed before the command was done, whatever status the engine stopped with. */
    readonly timedOut: boolean;
    readonly stdout: string;
    readonly stderr: string;
}

type Piped<Stdio, Place extends 0 | 1 | 2, Stream> = (Stdio extends readonly unknown[] ? Stdio[Place] : Stdio) extends StdioPipe ? Stream : null;

/** A started command. A stream is `null` where `stdio` gives it no pipe. */
export type Child<Stdio extends StdioOptions = 'pipe'> = ChildProcessByStdio<Piped<Stdio, 0, Writable>, Piped<Stdio, 1, Readable>, Piped<Stdio, 2, Readable>>;

/** The engine, and the folder and environment its commands start in. */
export class Engine {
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
        const [stdout, stderr] = [collectOutput(child.stdout), collectOutput(child.stderr)];
        await once(child, 'exit');
        await setImmediate();
        await setImmediate();
        child.stdout.destroy();
        child.stderr.destroy();
        signal?.throwIfAborted();
        return { status: child.exitCode, signal: child.signalCode, timedOut: child.killed, stdout: stdout.join(''), stderr: stderr.join('') };
    }

    async invoke<Name extends keyof Operations>(name: Name, input: NoInfer<Operations[Name]['input']>, { signal, timeout, onProgress }: OperationOptions = {}): Promise<OperationResult<Operations[Name]['output']>> {
        signal?.throwIfAborted();
        const request = JSON.stringify(input, encodeNumber);
        const child = this.start(['--progress', onProgress === undefined ? 'none' : 'json', 'internal', 'operation', name], { timeout });
        const ended = once(child, 'close');
        using _stopping = signal && addAbortListener(signal, () => { child.kill(); });
        const response = text(child.stdout);
        const progress = onProgress === undefined ? text(child.stderr) : readProgress(child.stderr, onProgress);
        const sent = pipeline(Readable.from([request]), child.stdin).catch((error: unknown) => {
            if (!Error.isError(error) || !('code' in error) || error.code !== 'EPIPE') throw error;
        });
        const [output, diagnostics] = await Promise.all([response, progress, ended, sent]).catch(async (error: unknown) => {
            child.kill();
            child.stderr.resume();
            await ended.catch(() => {});
            throw error;
        });
        signal?.throwIfAborted();
        try {
            return JSON.parse(output, decodeInteger) as OperationResult<Operations[Name]['output']>;
        } catch (cause) {
            throw new Error(`Operation ${name} ended with ${child.signalCode ?? child.exitCode} before returning a result${diagnostics.length > 0 ? `\n${diagnostics}` : ''}`, { cause });
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const collectOutput = (stream: Readable): readonly string[] => {
    const chunks: string[] = [];
    stream.setEncoding('utf8').on('data', (chunk: string) => { chunks.push(chunk); });
    return chunks;
};

async function readProgress(stream: Readable, onProgress: NonNullable<OperationOptions['onProgress']>): Promise<string> {
    using lines = createInterface({ input: stream, crlfDelay: Infinity });
    const diagnostics: string[] = [];
    for await (const line of lines) {
        if (line.startsWith(PROGRESS_PREFIX)) {
            await onProgress(JSON.parse(line.slice(PROGRESS_PREFIX.length), decodeInteger) as Progress);
        } else {
            diagnostics.push(line);
        }
    }
    return diagnostics.join('\n');
}
