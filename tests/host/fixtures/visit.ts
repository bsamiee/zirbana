import postgres from 'postgres';
import type { Fixture, Queue, RelationalDatabase } from 'zirbana/connections';
import { Engine } from 'zirbana/engine';
import { send, work } from 'zirbana/jobs';
import { fixture } from 'zirbana/testing';

interface Leases {
    readonly db: Fixture<RelationalDatabase>;
    readonly signed: Fixture<Queue<string>>;
}

type Process<Connection> = Pick<Fixture<Connection>, 'key' | 'read'>;

interface Shop extends Leases {
    readonly app: { readonly app: string; readonly resources: Readonly<Record<'db' | 'signed', Fixture<object>>>; readonly processes: { readonly web: Process<{ readonly url: string }>; readonly 'order-worker': Process<object> } };
}

const [, , executable = ''] = process.argv;
const engine = new Engine({ executable });

const load = async <Fixtures>(app: string): Promise<Fixtures> => (await import(`${process.cwd()}/${app}.ts`) as { readonly fixtures: Fixtures }).fixtures;

const visit = async (url: string): Promise<string> => (await (await fetch(url)).text()).trim();

const deliver = async ({ db, signed }: Leases): Promise<{ readonly payloads: readonly string[]; readonly posted: number }> => {
    await using leased = await fixture({ main: db, signed }, { engine });
    await using sql = postgres(leased.main.poolUrl);
    await sql`CREATE TABLE ledger (amount integer)`;
    await sql.begin((transaction) => send(transaction, leased.signed, 'indigo'));
    const [payloads, stop] = [new Array<string>(), new AbortController()];
    await work(leased.signed, async (job) => {
        payloads.push(job.payload);
        const quote = await job.stepInTransaction('quote', sql.begin, async (transaction) => {
            const [{ amount }] = await transaction<[{ readonly amount: number }]>`INSERT INTO ledger VALUES (7) RETURNING amount`;
            return amount;
        });
        await job.completeInTransaction(sql.begin, (transaction) => transaction`INSERT INTO ledger VALUES (${-quote})`);
        stop.abort();
    }, { engine, signal: stop.signal });
    const [{ posted }] = await sql<[{ readonly posted: number }]>`SELECT count(*)::int AS posted FROM ledger WHERE abs(amount) = 7`;
    return { payloads, posted };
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
