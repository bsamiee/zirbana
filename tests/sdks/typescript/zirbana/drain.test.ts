import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { createInterface } from 'node:readline';
import { test } from 'node:test';
import { queue, scriptEngine, SHUTDOWN, workflow } from './exchange.ts';

// --- [TESTS] ---------------------------------------------------------------------------

await test('SIGTERM drains a worker, and a second one ends its program', { timeout: 20_000 }, async (context) => {
    const program = `
        import { once } from 'node:events';
        import { setTimeout } from 'node:timers/promises';
        import { Engine } from 'zirbana/engine';
        import { work } from 'zirbana/jobs';
        const [directory, rest] = process.argv.slice(1);
        await work(${JSON.stringify(queue)}, async () => {
            console.log('running');
            await once(process, 'SIGTERM');
            console.log('draining');
            await setTimeout(Number(rest));
        }, { engine: new Engine({ directory, executable: process.execPath }) });
        console.log(process.listenerCount('SIGTERM') + process.listenerCount('SIGINT'));
    `;
    await Promise.all([
        { name: 'drained', rest: 0, output: ['running', 'draining', '0'], ended: [0, null] },
        { name: 'ended', rest: 60_000, output: ['running', 'draining'], ended: [null, 'SIGTERM'] },
    ].map(({ name, rest, output, ended }) => context.test(name, async (row) => {
        const { turns } = workflow({ engine: [], worker: ['shutdown', null] });
        const { path } = await scriptEngine(row, { turns: rest > 0 ? turns.slice(0, 1) : turns });
        const child = spawn(process.execPath, ['--input-type=module', '--eval', program, path, String(rest)], { cwd: import.meta.dirname, stdio: ['ignore', 'pipe', 'inherit'] });
        const closed = once(child, 'close');
        const printed: string[] = [];
        for await (const line of createInterface({ input: child.stdout })) {
            printed.push(line);
            if (line === 'running' || (line === 'draining' && rest > 0)) child.kill('SIGTERM');
        }
        assert.deepEqual({ printed, ended: await closed }, { printed: output, ended });
    })));
});

await test('one signal drains every worker of a program, and Node warns of no leak', { timeout: 20_000 }, async (context) => {
    const { path } = await scriptEngine(context, { turns: [{ engine: [], worker: ['shutdown'] }, SHUTDOWN] });
    const program = `
        import { setImmediate } from 'node:timers/promises';
        import { Engine } from 'zirbana/engine';
        import { work } from 'zirbana/jobs';
        const engine = new Engine({ directory: process.argv[1], executable: process.execPath });
        const count = () => { console.log(process.listenerCount('SIGTERM'), process.listenerCount('SIGINT')); };
        process.on('warning', ({ message }) => { console.log(message); });
        const working = Array.from({ length: 11 }, () => work(${JSON.stringify(queue)}, () => {}, { engine }));
        await setImmediate();
        count();
        process.kill(process.pid, 'SIGTERM');
        await Promise.all(working);
        count();
    `;
    const { status, stdout } = spawnSync(process.execPath, ['--input-type=module', '--eval', program, path], { cwd: import.meta.dirname, encoding: 'utf8', timeout: 15_000 });
    assert.deepEqual([status, stdout.trimEnd().split('\n')], [0, ['1 1', '0 0']]);
});
