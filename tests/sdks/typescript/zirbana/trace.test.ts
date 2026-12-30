import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { test } from 'node:test';
import { context, ROOT_CONTEXT, trace } from '@opentelemetry/api';
import { send } from 'zirbana/jobs';
import { queue } from './exchange.ts';
import { installTracing } from './tracing.ts';

// --- [TESTS] ---------------------------------------------------------------------------

await test('a send carries the trace it is made in, and a stated header wins', async () => {
    installTracing();
    const transaction = { query: (_text: string, parameters: readonly unknown[]) => Promise.resolve({ rows: [{ id: parameters[4] }] }) };
    const active = trace.setSpanContext(ROOT_CONTEXT, { traceId: '0af7651916cd43dd8448eb211c80319c', spanId: 'b7ad6b7169203331', traceFlags: 1 });
    const sent = (headers?: Readonly<Record<string, string>>) => context.with(active, () => send(transaction, { ...queue, role: 'sender' }, null, { headers }));
    assert.deepEqual([await sent(), await sent({ traceparent: 'stated' })], [{ id: '{"traceparent":"00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"}' }, { id: '{"traceparent":"stated"}' }]);
});

await Promise.all([
    { api: 'absent', resolved: "next(specifier, { ...context, parentURL: 'file:///absent.js' })", warnings: 0 },
    { api: 'broken', resolved: "{ shortCircuit: true, format: 'module', url: 'data:text/javascript,throw new Error(%22no global scope%22)' }", warnings: 1 },
].map(({ api, resolved, warnings }) => test(`jobs are sent without a trace where the tracing API is ${api}, and a broken one is named once`, { timeout: 10_000 }, () => {
    const program = `
        import { registerHooks } from 'node:module';
        registerHooks({ resolve: (specifier, context, next) => (specifier === '@opentelemetry/api' ? ${resolved} : next(specifier, context)) });
        let warnings = 0;
        process.on('warning', () => { warnings += 1; });
        const { send } = await import('zirbana/jobs');
        const transaction = { query: (_text, parameters) => Promise.resolve({ rows: [{ id: parameters[4] }] }) };
        const sent = await Promise.all([1, 2].map(() => send(transaction, { name: 'mail', role: 'sender' }, null)));
        process.on('exit', () => { console.log(JSON.stringify([warnings, ...sent.map(({ id }) => id)])); });
    `;
    const { status, stdout } = spawnSync(process.execPath, ['--input-type=module', '--eval', program], { cwd: import.meta.dirname, encoding: 'utf8' });
    assert.deepEqual([status, JSON.parse(stdout)], [0, [warnings, '{}', '{}']]);
})));
