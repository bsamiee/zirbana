import { once } from 'node:events';
import process from 'node:process';
import postgres from 'postgres';
import { Engine } from 'zirbana/engine';
import { send, work, type Job } from 'zirbana/jobs';

// --- [TYPES] ---------------------------------------------------------------------------

interface Parcel {
    readonly parcel: string;
    readonly route: readonly string[];
    readonly cargo: Exclude<Parameters<typeof send>[2], bigint>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const [executable = '', url = ''] = process.argv.slice(2);
const queue = (name: string) => ({ store: 'postgres', role: 'private', name, url, poolUrl: url }) as const;

const settings = {
    prepare: false,
    transform: { ...postgres.pascal, json: true },
    types: { json: { to: 114, from: [114, 3802], serialize: (value: unknown) => JSON.stringify({ json: value }), parse: JSON.parse } },
};
await using sql = postgres<{}>(url, settings);

const carry = async ({ id, attempt, payload }: Job, signal: AbortSignal): Promise<void> => {
    const parcel = payload as Parcel;
    await sql.begin(async (transaction) => {
        const archive = () => send(transaction, queue('archive'), { ...parcel, attempt }, { key: id, delay: '1 hour', headers: { stop: 'typescript' } });
        const [first, repeated] = await Promise.all([archive(), archive()]);
        await transaction`INSERT INTO receipt (job) VALUES (${first.id}::uuid), (${repeated.id}::uuid)`;
        await Promise.all(parcel.route.map((stop) => send(transaction, queue(stop), { ...parcel, route: [] })));
        if (attempt === 1 && !signal.aborted) await once(signal, 'abort');
        signal.throwIfAborted();
    });
};

// --- [ENTRY_POINTS] --------------------------------------------------------------------

const stop = new AbortController();
process.once('SIGTERM', () => { stop.abort(); });
await work(queue('typescript'), carry, { engine: new Engine({ executable }), signal: stop.signal, slots: 2, timeout: '2s', retry: { initial: '1ms' } });
