use core::error::Error;

use sqlx::ConnectOptions;
use tokio::process::Command;
use zirbana_jobs::postgres::schema::StreamStorage;
use zirbana_jobs_tests::postgres::{Jobs, local, stream};
use zirbana_postgres::replication;

// --- [VALUES] --------------------------------------------------------------------------

const UPLOADS: &str = "uploads";
const RENDERED: &str = "rendered";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn publish(queue: &str, body: &str) -> Result<(), Box<dyn Error>> {
    let app = [
        "import assert from 'node:assert/strict';
        import postgres from 'postgres';
        import { records, send, streamCursor } from 'zirbana/jobs';
        import { currentPosition, readAfter } from 'zirbana/replication';

        const [url, name] = process.argv.slice(1);
        const queue = { store: 'postgres', role: 'sender', name, url };
        const json = { to: 114, from: [114, 3802], serialize: value => JSON.stringify({ json: value }), parse: JSON.parse };
        await using sql = postgres(url, { prepare: false, transform: { ...postgres.pascal, json: true }, types: { json } });
        await using observer = postgres(url);
        await observer`CREATE TABLE orders (id integer PRIMARY KEY)`;
        ",
        body,
    ]
    .concat();
    let jobs = Jobs::of(&[local(UPLOADS), stream(RENDERED, StreamStorage::default())]).await?;
    replication::install(&mut *jobs.pool().acquire().await?).await?;
    let mut url = jobs.login().to_url_lossy();
    url.set_query(None);
    let mut node = Command::new("node");
    node.args(["--input-type=module", "--eval", &app, "--", url.as_str(), queue]).current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../../sdks/typescript/zirbana"));
    node.kill_on_drop(true).status().await?.exit_ok()?;
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_order_and_its_send_share_commit_savepoint_and_rollback_and_a_retry_gets_the_first_receipt() -> Result<(), Box<dyn Error>> {
    publish(
        UPLOADS,
        "const checkout = async (tx, id, options) => {
              await tx`INSERT INTO orders (id) VALUES (${id})`;
              return send(tx, queue, { orderId: id }, { key: 'checkout', ...options });
          };
          const decline = async tx => {
              await checkout(tx, 17);
              throw new RangeError('declined');
          };
          await assert.rejects(sql.begin(decline), RangeError);
          const first = await sql.begin(async tx => {
              await assert.rejects(tx.savepoint(decline), RangeError);
              const receipt = await checkout(tx, 29, { delay: '1 hour', deadline: '2 hours', keyRetention: '3 hours' });
              assert.deepEqual([...await observer`SELECT id FROM jobs.job`], []);
              return receipt;
          });
          assert.deepEqual(await sql.begin(tx => checkout(tx, 31)), first);
          assert.deepEqual([...await observer`SELECT id FROM orders ORDER BY id`], [{ id: 29 }, { id: 31 }]);
          const stored = await observer`
              SELECT id, message, key_retention = '3 hours' AS retains, deadline - enqueued_at BETWEEN '119 minutes' AND '121 minutes' AS expires,
                     visible_at - enqueued_at BETWEEN '59 minutes' AND '61 minutes' AS waits FROM jobs.job`;
          assert.deepEqual([...stored], [{ id: first, message: { orderId: 29 }, retains: true, expires: true, waits: true }]);",
    )
    .await
}

#[tokio::test]
async fn a_message_arrives_with_its_types_and_digits_whatever_its_client_does_to_json_or_leaves_the_order_open() -> Result<(), Box<dyn Error>> {
    publish(
        UPLOADS,
        r#"const kept = [
               ['object', { orderId: 'a', lines: [{ note: 'a\\u0000b' }, { note: null }] }],
               ['array', [0.1, -0.5, 1e-7, true, [], {}, '', '𐍈\u2028']],
               ['string', '{"order":17}'], ['string', 'null'], ['string', '9007199254740993'],
               ['number', 0], ['boolean', false], ['null', null],
           ];
           const headers = { tenantId: 'acme', count: '17', metadata: '{"a":1}', '𐍈': '' };
           const exact = [Number.MAX_SAFE_INTEGER, 9007199254740993n, -9223372036854775809n, 18446744073709551617n];
           const order = (id, payload, options) => sql.begin(async tx => {
               await tx`INSERT INTO orders (id) VALUES (${id})`;
               return send(tx, queue, payload, options);
           });
           const expected = await sql.begin(async tx => {
               for (const payload of [2 ** 53, { ids: [1, -(2 ** 53)] }, NaN, { total: -Infinity }])
                   await assert.rejects(send(tx, queue, payload), RangeError);
               return Array.fromAsync(kept, async ([kind, message]) => ({ id: await send(tx, queue, message, { headers }), kind, message, headers }));
           });
           const digits = await order(30, exact);
           await assert.rejects(order(17, 1, { delay: '-1 second' }), { code: 'JB003' });
           await assert.rejects(order(17, 'a\u0000b'), { code: '22P05' });
           await assert.rejects(order(17, '\ud800'), { code: '22P02' });
           await assert.rejects(order(17, 10n ** 140000n), { code: '22003' });
           assert.deepEqual([...await observer`SELECT id FROM orders`], [{ id: 30 }]);
           const [{ numbers }] = await observer`SELECT ARRAY(SELECT jsonb_path_query(message::jsonb, '$[*]')::text) AS numbers FROM jobs.job WHERE id = ${digits}`;
           assert.deepEqual(numbers, exact.map(String));
           const delivered = await observer`
               SELECT job->>'id' AS id, json_typeof(job->'payload') AS kind, job->'payload' AS message, job->'headers' AS headers
               FROM json_array_elements(jobs.lease(${name}, ARRAY(SELECT uuidv7() FROM generate_series(1, ${kept.length + 2})), 5, '1 minute', NULL)->'grants') lease
                   CROSS JOIN LATERAL (SELECT lease->'envelope') envelope (job) WHERE job->>'id' <> ${digits}
           `;
           assert.deepEqual(new Set(delivered), new Set(expected));"#,
    )
    .await
}

#[tokio::test]
async fn a_server_follows_a_stream_through_a_lost_session_and_a_client_goes_on_behind_its_cursor() -> Result<(), Box<dyn Error>> {
    publish(
        RENDERED,
        "const events = { store: 'postgres', name, url, poolUrl: url, app: 'media', tls: false };
          const submit = (payload, options) => sql.begin(tx => send(tx, events, payload, options));
          const next = async reader => (await reader.next()).value;
          const before = await streamCursor(sql, events);
          const live = records(sql, events);
          assert.deepEqual(await next(live), { kind: 'keepalive', cursor: before });
          const arriving = next(live);
          const first = await submit({ total: 9007199254740993n }, { key: 'cat', headers: { tenant: 'acme' } });
          const { cursor, sent, ...record } = await arriving;
          assert.ok(sent instanceof Date);
          assert.deepEqual(record, { kind: 'record', position: 0, id: first, key: 'cat', headers: { tenant: 'acme' }, payload: { total: 9007199254740993n } });
          const behind = next(live);
          const [{ cut }] = await observer`SELECT count(pg_terminate_backend(pid))::int AS cut FROM pg_stat_activity WHERE query ILIKE 'listen%' AND datname = current_database()`;
          assert.equal(cut, 1);
          const second = await submit('b');
          assert.equal((await behind).id, second);
          await live.return();
          for (const [options, expected] of [[{ after: cursor }, [second]], [{ from: 'start' }, [first, second]], [{ from: 1 }, [second]]]) {
              const reader = records(sql, events, options);
              assert.deepEqual(await Array.fromAsync(expected, async () => (await next(reader)).id), expected);
              await reader.return();
          }
          await assert.rejects(records(sql, events, { after: 'yesterday' }).next(), { code: 'JB003' });",
    )
    .await
}

#[tokio::test]
async fn a_read_after_a_write_waits_where_the_write_is_and_cannot_write_itself() -> Result<(), Box<dyn Error>> {
    publish(
        UPLOADS,
        "const database = { poolUrl: url, readUrl: `${url}?application_name=reader` };
          await using reader = postgres(database.readUrl);
          const asked = [];
          const connect = address => {
              asked.push(address);
              return (address === url ? observer : reader).begin;
          };
          await observer`INSERT INTO orders (id) VALUES (29)`;
          const position = await currentPosition(observer, database);
          const list = tx => tx`SELECT id, current_setting('transaction_isolation') AS isolation FROM orders`;
          const read = (at, effect = list) => readAfter(connect, database, at, { timeout: 200 }, effect);
          assert.deepEqual([...await read(position)], [{ id: 29, isolation: 'repeatable read' }]);
          const later = position.replace(/[^/]+$/, 'FFFFFFFF');
          assert.deepEqual([...await read(later)], [{ id: 29, isolation: 'repeatable read' }]);
          assert.deepEqual(asked, [database.readUrl, database.readUrl, url]);
          await assert.rejects(read(position, tx => tx`INSERT INTO orders (id) VALUES (30)`), { code: '25006' });
          assert.deepEqual([...await observer`SELECT id FROM orders`], [{ id: 29 }]);",
    )
    .await
}
