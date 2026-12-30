import { AsyncLocalStorage } from 'node:async_hooks';
import { context, type Context, propagation, ROOT_CONTEXT, trace } from '@opentelemetry/api';

// --- [FIXTURES] ------------------------------------------------------------------------

/** Trace the program as an app does that has the OpenTelemetry SDK, with `traceparent` headers. */
export const installTracing = (): void => {
    const held = new AsyncLocalStorage<Context>();
    context.setGlobalContextManager({
        active: () => held.getStore() ?? ROOT_CONTEXT,
        with: (entered, run, self, ...given) => held.run(entered, () => run.apply(self, given)),
        bind: (_context, target) => target,
        enable() { return this; },
        disable() { return this; },
    });
    propagation.setGlobalPropagator({
        inject: (active, carrier, setter) => {
            const span = trace.getSpanContext(active);
            if (span) setter.set(carrier, 'traceparent', `00-${span.traceId}-${span.spanId}-01`);
        },
        extract: (active, carrier, getter) => {
            const [, traceId, spanId] = String(getter.get(carrier, 'traceparent')).split('-');
            return traceId === undefined || spanId === undefined ? active : trace.setSpanContext(active, { traceId, spanId, traceFlags: 1 });
        },
        fields: () => ['traceparent'],
    });
};

export const currentTrace = (): string | undefined => trace.getSpanContext(context.active())?.traceId;
