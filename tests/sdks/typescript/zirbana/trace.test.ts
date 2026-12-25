import assert from 'node:assert/strict';
import { AsyncLocalStorage } from 'node:async_hooks';
import { spawnSync } from 'node:child_process';
import { test } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { context as contexts, createContextKey, propagation, ROOT_CONTEXT, type Context } from '@opentelemetry/api';
import { send } from 'zirbana/jobs';
import { delivered, exchanged, queue, quiet } from './exchange.ts';

// --- [TESTS] ---------------------------------------------------------------------------

await test('a job carries the trace of its sender to its handler, and a stated header wins', { timeout: 10_000 }, async (context) => {
    const [held, trace] = [new AsyncLocalStorage<Context>(), createContextKey('trace')];
    contexts.setGlobalContextManager({
        active: () => held.getStore() ?? ROOT_CONTEXT,
        with: (entered, run, self, ...given) => held.run(entered, () => run.apply(self, given)),
        bind: (_context, target) => target,
        enable() { return this; },
        disable() { return this; },
    });
    propagation.setGlobalPropagator({
        inject: (active, carrier, setter) => { setter.set(carrier, 'traceparent', String(active.getValue(trace))); },
        extract: (active, carrier, getter) => active.setValue(trace, getter.get(carrier, 'traceparent')),
        fields: () => ['traceparent'],
    });
    context.after(() => {
        contexts.disable();
        propagation.disable();
    });
    const transaction = { query: (_text: string, parameters: readonly unknown[]) => Promise.resolve({ rows: [{ id: parameters.at(-1) }] }) };
    const sent = (headers?: Readonly<Record<string, string>>) =>
        contexts.with(ROOT_CONTEXT.setValue(trace, 'order'), () => send(transaction, { ...queue, role: 'sender' }, null, { headers }));
    assert.deepEqual([await sent(), await sent({ traceparent: 'stated' })], [{ id: '{"traceparent":"order"}' }, { id: '{"traceparent":"stated"}' }]);

    const observed: unknown[] = [];
    const raw = delivered('null', 1, '{"Traceparent":"order"}').toString('latin1');
    await exchanged(context, { turns: [{ engine: [], raw, worker: [null] }, quiet] }, async () => {
        await setImmediate();
        observed.push(contexts.active().getValue(trace));
    });
    assert.deepEqual(observed, ['order']);
});

await Promise.all([
    { api: 'absent', resolved: "next(specifier, { ...context, parentURL: 'file:///absent.js' })", warned: [] },
    {
        api: 'broken',
        resolved: "{ shortCircuit: true, format: 'module', url: 'data:text/javascript,throw new Error(%22no global scope%22)' }",
        warned: ['@opentelemetry/api is installed and does not load, so jobs carry no trace: no global scope'],
    },
].map(({ api, resolved, warned }) => test(`jobs are sent without a trace where the tracing API is ${api}, and a broken one is named once`, { timeout: 10_000 }, () => {
    const program = `
        import { registerHooks } from 'node:module';
        registerHooks({ resolve: (specifier, context, next) => (specifier === '@opentelemetry/api' ? ${resolved} : next(specifier, context)) });
        process.on('warning', ({ message }) => { console.log(message); });
        const { send } = await import('zirbana/jobs');
        const transaction = { query: (_text, parameters) => Promise.resolve({ rows: [{ id: parameters.at(-1) }] }) };
        const sent = await Promise.all([1, 2].map(() => send(transaction, { name: 'mail', role: 'sender' }, null)));
        process.on('exit', () => { console.log(...sent.map(({ id }) => id)); });
    `;
    const { status, stdout } = spawnSync(process.execPath, ['--input-type=module', '--eval', program], { cwd: import.meta.dirname, encoding: 'utf8' });
    assert.deepEqual([status, stdout.trimEnd().split('\n')], [0, [...warned, '{} {}']]);
})));
