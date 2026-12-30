import { format } from 'node:util';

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

/** Whether PostgreSQL refused a commit, so that nothing was written. A lost connection, a shutdown or a crash leaves the outcome open. */
const isRefused = (error: unknown): boolean => {
    const { code } = describeFailure(error);
    return code !== undefined && !['08', '57', '58', 'XX'].includes(code.slice(0, 2));
};

// --- [EXPORTS] -------------------------------------------------------------------------

export { describeFailure, explain, isRefused };
