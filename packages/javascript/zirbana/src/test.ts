import { spawn } from 'node:child_process';
import type { Socket } from 'node:net';
import { createInterface } from 'node:readline';
import { type RelationalDatabase, type Request, relationalDatabase } from './generated/zirbana.ts';
import { engine } from './platform.ts';

// --- [TYPES] ---------------------------------------------------------------------------

type Fixed<Asked extends Request> = Asked extends { readonly postgres: unknown } ? RelationalDatabase : never;

type Answer = { readonly id: number; readonly result: unknown } | { readonly id: number | null; readonly error: { readonly message: string } };

type Ask = (method: 'fixture' | 'release', params: object) => Promise<unknown>;

// --- [SERVICES] ------------------------------------------------------------------------

let attached: Promise<Ask> | undefined;

const attach = (): Promise<Ask> => {
    const binary = engine();
    const child = spawn(binary, ['session', 'attach'], { stdio: ['pipe', 'pipe', 'inherit'] });
    const hold = Promise.withResolvers<unknown>();
    const waiting = new Map([[0, hold]]);
    const settled = (id: number, settle: (answered: PromiseWithResolvers<unknown>) => void): void => {
        const answered = waiting.get(id);
        waiting.delete(id);
        if (answered !== undefined) settle(answered);
        if (waiting.size === 0) child.unref();
    };
    const failed = (error: Error): void => {
        for (const id of waiting.keys()) settled(id, ({ reject }) => reject(error));
    };
    let next = 1;
    const ask: Ask = (method, params) => {
        const id = next++;
        const line = `${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`;
        const answered = Promise.withResolvers<unknown>();
        waiting.set(id, answered);
        child.ref();
        child.stdin.write(line, (error) => {
            if (error) settled(id, ({ reject }) => reject(new Error(`zirbana: could not write ${method} to \`session attach\``, { cause: error })));
        });
        return answered.promise;
    };
    createInterface({ input: child.stdout }).on('line', (line) => {
        const answer = JSON.parse(line) as Answer;
        const settle =
            'error' in answer
                ? ({ reject }: PromiseWithResolvers<unknown>) => reject(new Error(`zirbana: ${answer.error.message}`))
                : ({ resolve }: PromiseWithResolvers<unknown>) => resolve(answer.result);
        for (const id of answer.id === null ? [...waiting.keys()] : [answer.id]) settled(id, settle);
    });
    child.on('error', (error) => failed(new Error(`zirbana: could not start ${binary}`, { cause: error })));
    child.stdin.on('error', (error) => failed(new Error("zirbana: the engine's `session attach` closed its input", { cause: error })));
    child.on('close', (status, signal) => {
        attached = undefined;
        failed(new Error(`zirbana: the engine's \`session attach\` ended with ${signal ?? `status ${status}`}`));
    });
    return hold.promise.then(() => {
        (child.stdin as Partial<Pick<Socket, 'unref'>>).unref?.();
        (child.stdout as unknown as Socket).unref();
        return ask;
    });
};

// --- [OPERATIONS] ----------------------------------------------------------------------

export const fixture = async <const Asked extends Request>(
    request: Asked,
    options: { readonly instance?: 'shared' | 'own' } = {},
): Promise<Fixed<Asked> & AsyncDisposable> => {
    const ask = await (attached ??= attach());
    const answered = await ask('fixture', { request, instance: options.instance ?? 'shared' });
    const { handle, values } = answered as { readonly handle: number; readonly values: Readonly<Record<string, string>> };
    const release = async (): Promise<void> => void (await ask('release', { handle }));
    try {
        return Object.defineProperty(relationalDatabase(values), Symbol.asyncDispose, { value: release }) as Fixed<Asked> & AsyncDisposable;
    } catch (refused) {
        await release();
        throw refused;
    }
};
