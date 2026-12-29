import type { Readable } from 'node:stream';
import { text } from 'node:stream/consumers';
import type { Child, Invocation } from '#engine';
import { decodeInteger, readLines } from '#exchange';
import { PROGRESS_PREFIX, type OperationResult, type Operations, type Progress, type RunFollowInput } from '#operations';

// --- [TYPES] ---------------------------------------------------------------------------

class OperationError extends Error {
    readonly operation: keyof Operations;
    readonly status: number | null;
    readonly signal: NodeJS.Signals | null;
    readonly timedOut: boolean;
    readonly diagnostics: string;
    readonly follow: RunFollowInput | undefined;

    constructor(operation: keyof Operations, child: Child, diagnostics: string, follow: RunFollowInput | undefined, cause: unknown) {
        super(`Operation ${operation} ended with ${child.signalCode ?? child.exitCode} before returning a result${diagnostics.length > 0 ? `\n${diagnostics}` : ''}`, { cause });
        this.name = 'OperationError';
        this.operation = operation;
        this.status = child.exitCode;
        this.signal = child.signalCode;
        this.timedOut = child.killed;
        this.diagnostics = diagnostics;
        this.follow = follow;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const isResult = (reply: unknown): reply is OperationResult<unknown> =>
    isRecord(reply) && ((reply['status'] === 'completed' && 'result' in reply) || (reply['status'] === 'failed' && 'failure' in reply));

async function readProgress(stream: Readable, args: Invocation) {
    const onProgress = args[2]?.onProgress;
    let follow: RunFollowInput | undefined = args[0] === 'run follow' || args[0] === 'run cancel' || args[0] === 'run resume' ? { ...args[1] } : undefined;
    if (onProgress === undefined) return { diagnostics: (await text(stream)).trimEnd(), follow };
    const diagnostics: string[] = [];
    for await (const line of readLines(stream.setEncoding('utf8').iterator({ destroyOnReturn: false }))) {
        if (!line.startsWith(PROGRESS_PREFIX)) {
            diagnostics.push(line);
            continue;
        }
        const event = decodeEvent(line.slice(PROGRESS_PREFIX.length));
        if (event === undefined) continue;
        follow = begin(follow, event);
        await onProgress(event);
        follow = advance(follow, event);
    }
    return { diagnostics: diagnostics.join('').trimEnd(), follow };
}

const isRecord = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === 'object' && !Array.isArray(value);

const decodeEvent = (json: string): Progress | undefined => {
    try {
        return JSON.parse(json, decodeInteger) as Progress;
    } catch (cause) {
        if (cause instanceof SyntaxError || cause instanceof RangeError) return undefined;
        throw cause;
    }
};

const begin = (follow: RunFollowInput | undefined, event: Progress): RunFollowInput | undefined =>
    (event.kind === 'run' ? { ...follow, id: event.id, environment: event.environment } : follow);

const advance = (follow: RunFollowInput | undefined, event: Progress): RunFollowInput | undefined =>
    (event.kind === 'runEvent' && event.id === follow?.id && BigInt(event.sequence) === BigInt(follow.after ?? 0) + 1n ? { ...follow, after: event.sequence } : follow);

// --- [EXPORTS] -------------------------------------------------------------------------

export { isResult, OperationError, readProgress };
