import type { ChildProcess } from 'node:child_process';
import { format } from 'node:util';
import type { RunFollowInput } from '#operations';

// --- [TYPES] ---------------------------------------------------------------------------

interface Ending extends ErrorOptions {
    readonly timedOut?: boolean | undefined;
    readonly diagnostics?: string | undefined;
    readonly follow?: RunFollowInput | undefined;
}

/** The engine ended before it had done what it was started for: an operation, the work of a queue or the lease of a fixture. */
class EngineError extends Error {
    /** Exit status, or `null` when a signal ended the engine. Status 75 says that trying again can help. */
    readonly status: number | null;
    readonly signal: NodeJS.Signals | null;
    /** Whether the `timeout` of an operation passed before. */
    readonly timedOut: boolean;
    /** What an operation wrote beside its result. Workers and fixtures write to the standard error of this program. */
    readonly diagnostics: string;
    /** Position from which to follow the run that an operation began or named. */
    readonly follow: RunFollowInput | undefined;

    constructor(subject: string, { exitCode, signalCode }: Pick<ChildProcess, 'exitCode' | 'signalCode'>, { timedOut = false, diagnostics = '', follow, ...options }: Ending = {}) {
        const unstated = 'cause' in options ? explain(options.cause) : 'It wrote the cause to standard error';
        super(`${subject} ended with ${signalCode ?? `status ${exitCode}`}. ${diagnostics === '' ? unstated : diagnostics}`, options);
        this.name = 'EngineError';
        this.status = exitCode;
        this.signal = signalCode;
        this.timedOut = timedOut;
        this.diagnostics = diagnostics;
        this.follow = follow;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/** An error with everything that led to it: its causes, and the errors that an `AggregateError` holds. */
const causes = (error: unknown): ReadonlySet<unknown> => {
    const chain = new Set([error]);
    for (const cause of chain) {
        const inner = Error.isError(cause) ? [...(cause instanceof AggregateError ? cause.errors as unknown[] : []), cause.cause] : [];
        for (const next of inner.filter((given) => given !== undefined)) chain.add(next);
    }
    return chain;
};

const explain = (error: unknown): string => Array.from(causes(error), (cause) => (Error.isError(cause) ? cause.message || cause.name : format(cause))).join(': ').toWellFormed();

/** A failed call as the engine reads it. The SQLSTATE of a refused statement tells it a changed workflow from a lost connection. */
const describeFailure = (error: unknown): { readonly reason: string; readonly code: string | undefined } => {
    const codes = causes(error).values().map((cause) => (Error.isError(cause) && 'code' in cause ? String(cause.code) : ''));
    return { reason: explain(error), code: codes.find((code) => /^[\dF-X][\dA-Z]{4}$/u.test(code)) };
};

// --- [EXPORTS] -------------------------------------------------------------------------

export { describeFailure, EngineError, explain };
