import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { test } from 'node:test';
import { queue, scriptEngine, SHUTDOWN, workflow } from './exchange.ts';

// --- [TESTS] ---------------------------------------------------------------------------

await test('SIGTERM drains workers, and a late worker cannot intercept the second signal', { timeout: 20_000 }, async (context) => {
    const program = `
        import { once } from 'node:events';
        import { Engine } from 'zirbana/engine';
        import { work } from 'zirbana/jobs';
        const [directory, interrupt] = process.argv.slice(1);
        const queue = ${JSON.stringify(queue)};
        await work(queue, async (_job, over) => {
            const stopping = once(process, 'SIGTERM');
            process.kill(process.pid, 'SIGTERM');
            await stopping;
            await work(queue, () => {}, { engine: new Engine({ executable: '/absent' }) });
            if (interrupt) {
                process.kill(process.pid, interrupt);
                await once(over, 'abort');
            }
        }, { engine: new Engine({ directory, executable: process.execPath }) });
    `;
    await Promise.all(([undefined, 'SIGTERM'] as const).map((interrupt) => context.test(interrupt ?? 'drained', async (row) => {
        const { turns } = workflow({ engine: [], worker: ['shutdown'] }, { engine: [], worker: [null] });
        const { path, answers } = await scriptEngine(row, { turns: interrupt ? turns.slice(0, -1) : turns });
        const child = spawn(process.execPath, ['--input-type=module', '--eval', program, path, interrupt ?? ''], {
            cwd: import.meta.dirname, stdio: ['ignore', 'inherit', 'pipe'], signal: row.signal,
        });
        child.stderr.pipe(process.stderr, { end: false });
        assert.deepEqual(await once(child, 'close'), interrupt ? [null, interrupt] : [0, null]);
        if (!interrupt) assert.deepEqual((await answers()).slice(1), [['shutdown'], [{ complete: { id: 'a', delivery: 'a1', outcome: 'completed' } }]]);
    })));
});

await test('one signal during startup drains every worker and releases both signal handlers', { timeout: 20_000 }, async (context) => {
    const workers = await Promise.all(Array.from({ length: process.getMaxListeners() + 1 }, () =>
        scriptEngine(context, { turns: [{ engine: [], worker: ['shutdown'] }, SHUTDOWN] })));
    const program = `
        import { Engine } from 'zirbana/engine';
        import { work } from 'zirbana/jobs';
        process.on('warning', (warning) => {
            if (warning.name === 'MaxListenersExceededWarning') throw warning;
        });
        const working = process.argv.slice(1).map(directory =>
            work(${JSON.stringify(queue)}, () => {}, { engine: new Engine({ directory, executable: process.execPath }) }));
        process.emit('SIGINT');
        await Promise.all(working);
        process.kill(process.pid, 'SIGTERM');
    `;
    const child = spawn(process.execPath, ['--input-type=module', '--eval', program, ...workers.map(({ path }) => path)], {
        cwd: import.meta.dirname, stdio: 'inherit', signal: context.signal,
    });
    assert.deepEqual(await once(child, 'close'), [null, 'SIGTERM']);
    assert.deepEqual(await Promise.all(workers.map(async ({ answers }) => (await answers()).slice(1))), workers.map(() => [['shutdown']]));
});
