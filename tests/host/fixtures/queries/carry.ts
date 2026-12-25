import assert from 'node:assert/strict';
import postgres, { type ISql } from 'postgres';
import { queries } from './zirbana/resources.ts';

await using sql = postgres(process.env['DATABASE_URL']!, { transform: postgres.camel });
const rows = [...await queries.db.import(sql)];
type Row = (typeof rows)[number];

const expected: Row[] = [
    {
        id: 1,
        title: 'So "What"\\ 🎷',
        flagged: true,
        tracks: 5,
        plays: '9007199254740993',
        price: '12.50',
        loudness: -0.5,
        cover: Buffer.from([0, 255, 92]),
        released: new Date('1959-08-17'),
        sold_at: new Date('2026-12-23T20:02:03.456Z'),
        details: { note: null, parts: [1, 'b'] },
        tags: [null, 'a,b', '"\\', 'NULL', ''],
        counts: [['1', '9007199254740993'], [null, '4']],
        medium: 'vinyl',
        catalog_note: '100% "live" \\d ${label} 🎷',
    },
    {
        id: 2,
        title: '',
        flagged: null,
        tracks: null,
        plays: null,
        price: null,
        loudness: null,
        cover: null,
        released: null,
        sold_at: null,
        details: null,
        tags: null,
        counts: null,
        medium: null,
        catalog_note: '100% "live" \\d ${label} 🎷',
    },
];
assert.deepEqual(rows, expected);

const titled = new Map<string, Row>(rows.map((row) => [row.title, row]));
const write = async (client: ISql) => {
    const written = [];
    for (const row of titled.values()) {
        written.push(...await queries.db.writeSample(
            client, row.id, row.title, row.flagged, row.tracks, row.plays, row.price, row.loudness, row.cover, row.released, row.sold_at,
            row.details as object | null, row.tags, row.counts, row.medium as string | null, row.catalog_note,
        ));
    }
    return written;
};
await sql.begin(async (transaction) => {
    await write(transaction);
    const [whole] = await queries.db.writeSample(transaction, 3, 'whole', null, null, null, 10n, null, null, null, null, null, null, null, null, null);
    assert.equal(whole?.price, '10.00');
    await transaction.rollback();
});
assert.deepEqual(await write(sql), expected);

for (const prepare of [true, true, false]) {
    await using pooled = postgres(process.env['POOL_URL']!, { transform: postgres.camel, prepare, max: 1 });
    for (const _ of [1, 2]) assert.equal((await queries.db.import(pooled)).length, 2, `through the pooler where the client prepares: ${prepare}`);
}
