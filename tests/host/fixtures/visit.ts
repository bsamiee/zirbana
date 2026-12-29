import postgres from 'postgres';
import type { Queue, RelationalDatabase } from 'zirbana/connections';
import { Engine } from 'zirbana/engine';
import { send, work } from 'zirbana/jobs';
import { fixture, type Fixture, type Reader } from 'zirbana/testing';

interface Leases {
    readonly db: Fixture<RelationalDatabase>;
    readonly signed: Fixture<Queue<string>>;
}

interface Shop extends Leases {
    readonly app: { readonly app: string; readonly resources: Readonly<Record<'db' | 'signed', Fixture>>; readonly processes: { readonly web: Reader<{ readonly url: string }>; readonly 'order-worker': Reader } };
}

const [, , executable = ''] = process.argv;
const engine = new Engine({ executable });

const load = async <Fixtures>(app: string): Promise<Fixtures> => (await import(`${process.cwd()}/${app}.ts`) as { readonly fixtures: Fixtures }).fixtures;

const visit = async (url: string): Promise<string> => (await (await fetch(url)).text()).trim();

const deliver = async ({ db, signed }: Leases): Promise<readonly string[]> => {
    await using leased = await fixture({ main: db, signed }, { engine });
    await using sql = postgres(leased.main.poolUrl);
    await sql.begin((transaction) => send(transaction, leased.signed, 'indigo'));
    const [payloads, stop] = [new Array<string>(), new AbortController()];
    await work(leased.signed, (job) => {
        payloads.push(job.payload);
        stop.abort();
    }, { engine, signal: stop.signal });
    return payloads;
};

const [shop, archive] = await Promise.all([load<Shop>('shop'), load<Leases>('archive')]);
await using api = await fixture(shop.app, { engine });
const { web, 'order-worker': worker } = api.processes;
const before = await visit(web.url);
await worker.crash();
await worker.start();
await web.crash();
const isDown = await visit(web.url).then(() => false, () => true);
await web.start();
console.log(JSON.stringify({ pages: [before, await visit(web.url)], isDown, jobs: await Promise.all([deliver(shop), deliver(archive)]) }));
