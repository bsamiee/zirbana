import { createInterface } from 'node:readline';
import { Engine } from 'zirbana/engine';
import { fixture, type Fixture, type RelationalDatabase } from 'zirbana/testing';

const [, , executable = '', instance] = process.argv;
const engine = new Engine({ executable });
const { fixtures } = await import(`${process.cwd()}/resources.ts`) as { readonly fixtures: { readonly db: Fixture<RelationalDatabase> } };
const lines = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
const printed = ({ database, user, port, url, poolUrl, readUrl }: RelationalDatabase) => [database, user, port, url, poolUrl, readUrl];

await using kept = await fixture(fixtures.db, { engine });
try {
    await using scoped = await fixture(fixtures.db, { engine, instance: instance === 'own' ? 'own' : 'shared' });
    console.log(JSON.stringify([printed(scoped), printed(kept)]));
    await lines.next();
    throw new RangeError('left early');
} catch (cause) {
    if (!(cause instanceof RangeError)) throw cause;
}
console.log(JSON.stringify('left'));
await lines.next();
