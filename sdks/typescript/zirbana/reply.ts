import { createInterface } from 'node:readline';
import type { Readable } from 'node:stream';
import { text } from 'node:stream/consumers';
import type { Child, Invocation } from '#engine';
import { decodeInteger } from '#exchange';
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
    isRecord(reply) && ((reply['status'] === 'completed' && 'result' in reply) || (reply['status'] === 'failed' && isPhase(reply)));

async function readProgress(stream: Readable, args: Invocation) {
    let onProgress = args[2]?.onProgress;
    let follow: RunFollowInput | undefined = args[0] === 'run follow' || args[0] === 'run cancel' || args[0] === 'run resume' ? { ...args[1] } : undefined;
    if (onProgress === undefined) return { diagnostics: (await text(stream)).trimEnd(), follow };
    using lines = createInterface({ input: stream, crlfDelay: Infinity });
    const diagnostics: string[] = [];
    for await (const line of lines) {
        if (!line.startsWith(PROGRESS_PREFIX)) {
            diagnostics.push(line);
            continue;
        }
        if (onProgress === undefined) continue;
        let event: unknown;
        try {
            event = JSON.parse(line.slice(PROGRESS_PREFIX.length), decodeInteger);
        } catch (cause) {
            if (!(cause instanceof SyntaxError || cause instanceof RangeError)) throw cause;
        }
        const position = nextPosition(event, follow);
        if (position === null) {
            onProgress = undefined;
            continue;
        }
        await onProgress(event as Progress);
        follow = position;
    }
    return { diagnostics: diagnostics.join('\n'), follow };
}

const isRecord = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === 'object' && !Array.isArray(value);
const isCounter = (value: unknown, minimum = 1, limit: number | bigint = 2n ** 64n): value is number | bigint =>
    (typeof value === 'bigint' || (typeof value === 'number' && Number.isSafeInteger(value))) && value >= minimum && value < limit;
const uuidDigits = (id: string): string => id.toLowerCase().replaceAll(/^urn:uuid:|[{}-]/gu, '');
const isUuid = (value: string): boolean => /^[\da-f]{32}$/u.test(uuidDigits(value));

function isPhase(value: unknown): boolean {
    if (!isRecord(value)) return false;
    const { status, request, resumed, needs, retryIn, object, failure } = value;
    switch (status) {
        case 'completed': return true;
        case 'started': return typeof request === 'string' && isUuid(request) && typeof resumed === 'boolean';
        case 'submitted': return object === null || typeof object === 'string';
        case 'failed':
            return isRecord(failure) && typeof failure['class'] === 'string' && typeof failure['message'] === 'string' && typeof failure['cancelled'] === 'boolean'
                && Array.isArray(failure['diagnostics']) && (failure['next'] === null || isRecord(failure['next']));
        case 'waiting':
        case 'withheld': {
            if (!Array.isArray(needs) || !needs.every((address: unknown) => typeof address === 'string')) return false;
            if (status === 'withheld' || retryIn === null) return true;
            if (!isRecord(retryIn)) return false;
            const { secs, nanos } = retryIn;
            return isCounter(secs, 0) && isCounter(nanos, 0, 1e9);
        }
        default: return false;
    }
}

function nextPosition(event: unknown, follow: RunFollowInput | undefined): RunFollowInput | undefined | null {
    if (!isRecord(event)) return null;
    const { kind, id, environment, address } = event;
    switch (kind) {
        case 'session': return isRecord(event['value']) ? follow : null;
        case 'bucketRestore': return typeof address === 'string' && isRecord(event['conditions']) ? follow : null;
        case 'slackRetry': {
            const { receiver, delivery, occurrence, part } = event;
            return typeof receiver === 'string' && typeof delivery === 'string' && typeof occurrence === 'string' && isCounter(part, 0, 2 ** 32) ? follow : null;
        }
        case 'change':
        case 'runEvent':
            if (typeof address !== 'string' || !isPhase(event['phase'])) return null;
            if (kind === 'change') return follow;
            break;
        case 'run': break;
        default: return null;
    }
    if (typeof id !== 'string' || typeof environment !== 'string' || !isUuid(id)) return null;
    if (follow && ((follow.environment ?? 'local') !== environment || (follow.id !== id && uuidDigits(follow.id) !== uuidDigits(id)))) return null;
    if (kind === 'run') return { ...follow, id, environment };
    const { sequence, attempt, at } = event;
    if (typeof at !== 'string' || !isCounter(attempt) || !isCounter(sequence) || (follow && BigInt(sequence) !== BigInt(follow.after ?? 0) + 1n)) return null;
    return { id, environment, after: sequence };
}

// --- [EXPORTS] -------------------------------------------------------------------------

export { isResult, OperationError, readProgress };
