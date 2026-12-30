import assert from 'node:assert/strict';
import postgres, { type ISql } from 'postgres';
import { queries } from './zirbana/queries.ts';

const url = process.env['DATABASE_URL']!;
await using sql = postgres(url);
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
        fee: '12345678901234567890123456789012.5',
        loudness: -0.5,
        cover: Buffer.from([0, 255, 92]),
        code: '0198c0de-6f1a-7c3e-9b2d-5a4f3e2d1c0b',
        released: new Date('1959-08-17'),
        sold_at: new Date('2026-12-23T20:02:03.456Z'),
        length: '3 days 04:05:06.5',
        details: { note: null, parts: [1, 'b'] },
        tags: [null, 'a,b', '"\\', 'NULL', ''],
        counts: ['1', '9007199254740993', null],
        medium: '7-inch',
        media: ['tape', null, '7-inch'],
        sides: [4, null],
        catalog_note: '100% "live" \\d ${label} 🎷',
    },
    {
        id: 2,
        title: '',
        flagged: null,
        tracks: null,
        plays: null,
        price: null,
        fee: null,
        loudness: null,
        cover: null,
        code: null,
        released: null,
        sold_at: null,
        length: null,
        details: null,
        tags: null,
        counts: null,
        medium: null,
        media: null,
        sides: null,
        catalog_note: '100% "live" \\d ${label} 🎷',
    },
];
assert.deepEqual(rows, expected);

const write = async (client: ISql) => {
    const written = [];
    for (const row of rows) {
        written.push(...await queries.db.writeSample(
            client, row.id, row.title, row.flagged, row.tracks, row.plays, row.price, row.fee, row.loudness, row.cover, row.code, row.released, row.sold_at, row.length,
            row.details as object | null, row.tags, row.counts, row.medium, row.media, row.sides, row.catalog_note,
        ));
    }
    return written;
};

const verify = async (client: ISql) => {
    assert.deepEqual([...await queries.db.import(client)], expected);
    assert.deepEqual(await write(client), expected);
    assert.equal((await queries.db.clear(client)).count, rows.length);
    await assert.rejects(queries.db.overlap(client, null, 'infinity', null, null, null), RangeError);
    const [row] = await queries.db.overlap(client, [[1n, 2], ['3', null]], new Date(0), [3], 7, '[1,4]');
    assert.deepEqual(row, { grid: [['1', '2'], ['3', null]], at: new Date(0), has_three: true, rounded: '7', span: '[1,5)' });
};

const day = { to: 1082, from: [1082, 1184], serialize: (value: { text: string }) => value.text, parse: (text: string) => ({ text }) };
await using custom = postgres(url, { types: { bigint: postgres.BigInt, day } });
await verify(custom);
for (const [target, options] of [
    [url, { transform: { ...postgres.camel, json: true }, infer: true }],
    [url, { fetch_types: false }],
    [process.env['POOL_URL']!, { prepare: true }],
    [process.env['POOL_URL']!, { prepare: false }],
] as const) {
    await using client = postgres(target, { ...options, max: 1 });
    await verify(client);
}
await sql.begin(async (transaction) => {
    await write(transaction);
    await transaction.rollback();
});
assert.deepEqual(await write(sql), expected);
