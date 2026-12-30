import { once } from 'node:events';
import process from 'node:process';
import { Engine, OperationError, type RunOptions } from 'zirbana/engine';
import type { Progress, RunFollowInput } from 'zirbana/operations';

// --- [VALUES] --------------------------------------------------------------------------

const [, , directory = '', operation = '', ...rest] = process.argv;
const engine = new Engine({ directory, environment: { MODE: 'production' } });

// --- [OPERATIONS] ----------------------------------------------------------------------

const onProgress = (event: Progress): void => {
    if (event.kind === 'runEvent' && event.phase.status === 'waiting') console.log(JSON.stringify(Object.keys(event.phase.needs)));
};

const lose = async (answer: Promise<unknown>): Promise<RunFollowInput> => {
    const error = await answer.then(() => null, (cause: unknown) => cause);
    if (error instanceof OperationError && error.follow !== undefined) return error.follow;
    throw new Error('The run cannot be followed', { cause: error });
};

const follow = async (after: bigint): Promise<void> => {
    const started = await lose(engine.invoke('apply', {}, { onProgress }));
    const cancelled = await lose(engine.invoke('run-cancel', started, { onProgress }));
    const followed = await lose(engine.invoke('run-follow', { ...cancelled, after }, { onProgress }));
    const report = await engine.invoke('run-follow', followed);
    console.log(report.status === 'completed' ? `[${String(report.result.cursor)}]` : JSON.stringify(report));
};

const repeat = async (): Promise<void> => {
    const evaluated = await engine.invoke('config', {});
    console.log(JSON.stringify(evaluated.status === 'completed' ? await engine.invoke('config', {}, { definition: evaluated.result }) : evaluated));
};

const comply = async (): Promise<void> => {
    const refused = await engine.invoke('config', {});
    console.log(JSON.stringify(refused.status === 'failed' && refused.failure.next ? await engine.invoke(refused.failure.next, { onProgress }) : refused));
};

const execute = async (limits: RunOptions): Promise<void> => {
    const { status, stdout, stderr, timedOut } = await engine.run(rest, limits);
    process.stdout.write(stdout);
    process.stderr.write(timedOut ? `cancelled ${stderr}\n` : stderr);
    process.exitCode = status ?? 1;
};

const cancel = async (signal: AbortSignal): Promise<void> => {
    await execute({ signal }).catch((error: unknown) => {
        if (error !== signal.reason) throw error;
        console.error('cancelled');
        process.exitCode = 1;
    });
};

const start = async (): Promise<void> => {
    const child = engine.start(rest, { stdio: 'inherit' });
    await once(child, 'close');
    process.exitCode = child.exitCode ?? 1;
};

// --- [ENTRY_POINTS] --------------------------------------------------------------------

const operations = new Map<string, () => Promise<void>>([
    ['follow', () => follow(BigInt(rest[0] ?? '0'))],
    ['config', repeat],
    ['next', comply],
    ['start', start],
    ['cancel', () => cancel(AbortSignal.timeout(1000))],
    ['expire', () => execute({ timeout: 1000 })],
    ['run', () => execute({})],
]);
await operations.get(operation)?.();
