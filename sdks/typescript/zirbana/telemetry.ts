import { explain } from '#failure';

// --- [TYPES] ---------------------------------------------------------------------------

type Headers = Readonly<Record<string, string>>;

/** Context of a trace, which crosses a queue in the headers of a job. */
interface Tracing {
    /** Headers of the trace that is active here. */
    readonly inject: () => Headers;
    /** Do the work in the trace that these headers carry, whatever the case of their names. */
    readonly follow: <Result>(headers: Headers, work: () => Result) => Result;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const untraced: Tracing = { inject: () => ({}), follow: (_headers, work) => work() };

const load = async (): Promise<Tracing> => {
    try {
        import.meta.resolve('@opentelemetry/api');
    } catch {
        return untraced;
    }
    try {
        const { context, propagation, ROOT_CONTEXT } = await import('@opentelemetry/api');
        return {
            inject: () => {
                const headers = {};
                propagation.inject(context.active(), headers);
                return headers;
            },
            follow: (headers, work) => {
                const carrier = Object.fromEntries(Object.entries(headers).map(([name, value]) => [name.toLowerCase(), value]));
                return context.with(propagation.extract(ROOT_CONTEXT, carrier), work);
            },
        };
    } catch (error) {
        process.emitWarning(`@opentelemetry/api is installed and does not load, so jobs carry no trace: ${explain(error)}`);
        return untraced;
    }
};

let loaded: Promise<Tracing> | undefined;

/** The tracing API of the app, looked up once. An app without one sends and handles jobs without a trace. */
const loadTracing = (): Promise<Tracing> => (loaded ??= load());

// --- [EXPORTS] -------------------------------------------------------------------------

export { loadTracing, type Tracing };
