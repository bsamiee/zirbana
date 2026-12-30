use core::error::Error;

use rstest::rstest;
use sqlx::ConnectOptions;
use tokio::process::Command;
use zirbana_jobs::postgres::schema::StreamStorage;
use zirbana_jobs_tests::postgres::{installed, local, remote, stream};
use zirbana_postgres::replication;
use zirbana_postgres_tests::SharedServer;

// --- [FIXTURES] ------------------------------------------------------------------------

const LOCAL: (&str, &str) = ("uploads", "jobs.job");
const REMOTE: (&str, &str) = ("transcoded", "jobs.outbox");
const STREAM: (&str, &str) = ("rendered", "jobs.stream_buffer");

async fn publish((queue, table): (&str, &str), body: &str) -> Result<(), Box<dyn Error>> {
    let app = [
        "import assert from 'node:assert/strict';
        import postgres from 'postgres';
        import { records, send, streamCursor } from 'zirbana/jobs';
        import { currentPosition, readAfter } from 'zirbana/replication';

        const [url, name, table] = process.argv.slice(1);
        const queue = { store: 'postgres', role: 'sender', name, url };
        await using sql = postgres(url);
        await using observer = postgres(url);
        await observer`CREATE TABLE orders (id integer PRIMARY KEY, details jsonb)`;
        const orders = async (db = observer) => [...await db`SELECT id FROM orders`];
        const messages = async (db = observer) => [...await db`SELECT id, queue, message, headers FROM ${db(table)}`];
        ",
        body,
    ]
    .concat();
    let server = SharedServer::of_this_run()?;
    let pool = installed(&server, queue, &[local(LOCAL.0), remote(REMOTE.0), stream(STREAM.0, StreamStorage::default())]).await?;
    replication::install(&mut *pool.acquire().await?).await?;
    let mut url = pool.connect_options().to_url_lossy();
    url.set_query(None);
    let mut node = Command::new("node");
    node.args(["--input-type=module", "--eval", &app, "--", url.as_str(), queue, table]).current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../../sdks/typescript/zirbana"));
    node.kill_on_drop(true).status().await?.exit_ok()?;
    Ok(server.drop_database(&pool).await?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::local(LOCAL)]
#[case::outbox(REMOTE)]
#[tokio::test]
async fn the_order_and_its_send_share_commit_savepoint_and_rollback(#[case] queue: (&str, &str)) -> Result<(), Box<dyn Error>> {
    publish(
        queue,
        "const checkout = async (tx, id) => {
              await tx`INSERT INTO orders (id) VALUES (${id})`;
              const receipt = await send(tx, queue, { orderId: id }, { key: 'checkout' });
              assert.deepEqual(await orders(tx), [{ id }]);
              assert.deepEqual(await messages(tx), [{ id: receipt.id, queue: name, message: { orderId: id }, headers: {} }]);
              assert.deepEqual([await orders(), await messages()], [[], []]);
              return receipt;
          };
          const decline = async tx => {
              await checkout(tx, 17);
              await tx.rollback();
          };
          await sql.begin(decline);
          const committed = await sql.begin(async tx => {
              await tx.savepoint(decline);
              return checkout(tx, 29);
          });
          assert.deepEqual(await orders(), [{ id: 29 }]);
          assert.deepEqual(await messages(), [{ id: committed.id, queue: name, message: { orderId: 29 }, headers: {} }]);",
    )
    .await
}

#[tokio::test]
async fn retrying_checkout_keeps_the_original_receipt_and_delivery_until_completion() -> Result<(), Box<dyn Error>> {
    publish(
        LOCAL,
        "const submit = (tenantId, options) => sql.begin(async tx => {
              await tx`INSERT INTO orders (id) VALUES (29) ON CONFLICT DO NOTHING`;
              return send(tx, queue, { orderId: 29, tenantId }, { key: 'order-29', headers: { tenantId }, ...options });
          });
          const first = await submit('acme', { deadline: '2 hours' });
          assert.deepEqual(await submit('other', { delay: '1 hour' }), first);
          assert.deepEqual(await orders(), [{ id: 29 }]);
          assert.deepEqual(await messages(), [{ id: first.id, queue: name, message: { orderId: 29, tenantId: 'acme' }, headers: { tenantId: 'acme' } }]);
          const lease = () => observer`
              SELECT id, delivery, deadline - enqueued BETWEEN '119 minutes' AND '121 minutes' AS is_limited
              FROM jobs.lease(${name}, ARRAY(SELECT uuidv7() FROM generate_series(1, 2)), 5, '1 minute', NULL)`;
          const [job] = await lease();
          assert.deepEqual([job?.id, job?.is_limited], [first.id, true]);
          await observer`SELECT jobs.complete(${first.id}, ${job.delivery})`;
          const next = await submit('other', { keyRetention: '1 hour' });
          assert.notEqual(next.id, first.id);
          const repeated = await lease();
          assert.deepEqual(repeated.map(job => job.id), [next.id]);
          await observer`SELECT jobs.complete(${next.id}, ${repeated[0].delivery})`;
          assert.deepEqual(await submit('acme'), next);",
    )
    .await
}

#[rstest]
#[case::pascal("{ transform: { ...postgres.pascal, json: true } }", "{ order_id: 29 }")]
#[case::custom_json("{ types: { json: { to: 114, from: [114, 3802], serialize: value => JSON.stringify({ json: value }), parse: JSON.parse } } }", "{ json: { orderId: 29 } }")]
#[case::unprepared("{ prepare: false }", "{ orderId: 29 }")]
#[tokio::test]
async fn client_options_apply_to_app_data_and_leave_the_message_and_receipt_intact(#[case] options: &str, #[case] details: &str) -> Result<(), Box<dyn Error>> {
    publish(
        LOCAL,
        &[
            &format!("await using client = postgres(url, {options}); const details = {details};"),
            r#"
          const message = Object.freeze({ orderId: 29 });
          const headers = Object.freeze({ tenantId: 'acme', count: '17', metadata: '{"a":1}', '𐍈': '' });
          const receipt = await client.begin(async tx => {
              const sent = await send(tx, queue, message, { headers });
              await tx`INSERT INTO orders VALUES (29, ${tx.json(message)})`;
              return sent;
          });
          assert.deepEqual([...await observer`SELECT * FROM orders`], [{ id: 29, details }]);
          assert.deepEqual(await messages(), [{ id: receipt.id, queue: name, message, headers }]);"#,
        ]
        .concat(),
    )
    .await
}

#[tokio::test]
async fn a_lease_preserves_json_types_even_when_text_looks_like_json() -> Result<(), Box<dyn Error>> {
    publish(
        LOCAL,
        r#"const inputs = [
               ['object', { sku: 'a', lines: [{ note: null }] }],
               ['array', [0.1, -0.5, 1e-7, true, [], {}, '', '𐍈\u2028']],
               ['string', '{"order":17}'], ['string', 'null'], ['string', '9007199254740993'],
               ['number', 0], ['boolean', false], ['null', null],
           ];
           const expected = await sql.begin(tx => Array.fromAsync(inputs, async ([kind, message]) => {
               const { id } = await send(tx, queue, message);
               return { id, kind, message, headers: {} };
           }));
           const delivered = await observer`
               SELECT id, json_typeof(payload) AS kind, payload AS message, headers FROM jobs.lease(${name}, ARRAY(SELECT uuidv7() FROM generate_series(1, ${inputs.length + 1})), 5, '1 minute', NULL)
           `;
           assert.deepEqual(new Set(delivered), new Set(expected));"#,
    )
    .await
}

#[tokio::test]
async fn unsafe_numbers_leave_the_order_open_for_an_exact_retry() -> Result<(), Box<dyn Error>> {
    publish(
        LOCAL,
        "const [batch, single] = await sql.begin(async tx => {
              await tx`INSERT INTO orders (id) VALUES (29)`;
              const submit = payload => send(tx, queue, payload, { key: 'order-29' });
              await assert.rejects(submit(2 ** 53), RangeError);
              await assert.rejects(submit({ ids: [1, -(2 ** 53)] }), RangeError);
              await assert.rejects(submit(NaN), RangeError);
              await assert.rejects(submit({ total: -Infinity }), RangeError);
              return [await submit([Number.MAX_SAFE_INTEGER, 9007199254740993n, -9223372036854775809n]), await send(tx, queue, 18446744073709551617n)];
          });
          assert.deepEqual(await orders(), [{ id: 29 }]);
          const stored = await observer`
              SELECT id, json_typeof(message) AS kind, ARRAY(SELECT jsonb_path_query(message::jsonb, '$[*]')::text) AS numbers FROM ${observer(table)}
          `;
          assert.deepEqual(new Set(stored), new Set([
              { ...batch, kind: 'array', numbers: ['9007199254740991', '9007199254740993', '-9223372036854775809'] },
              { ...single, kind: 'number', numbers: ['18446744073709551617'] },
          ]));",
    )
    .await
}

#[tokio::test]
async fn what_a_queue_cannot_keep_aborts_the_order() -> Result<(), Box<dyn Error>> {
    publish(
        LOCAL,
        r"const submit = (id, note, delay) => sql.begin(async tx => {
              await tx`INSERT INTO orders (id) VALUES (${id})`;
              return send(tx, queue, { id, note }, { delay });
          });
          await assert.rejects(submit(17, '', '-1 second'), { code: 'JB003' });
          await assert.rejects(submit(17, 'a\u0000b'), { code: '22P05' });
          await assert.rejects(submit(17, '\ud800'), { code: '22P02' });
          await assert.rejects(submit(17, 10n ** 140000n), { code: '22003' });
          const note = 'a\\u0000b';
          const receipt = await submit(29, note);
          assert.deepEqual(await orders(), [{ id: 29 }]);
          assert.deepEqual(await messages(), [{ id: receipt.id, queue: name, message: { id: 29, note }, headers: {} }]);",
    )
    .await
}

#[tokio::test]
async fn a_server_follows_a_stream_through_a_lost_session_and_a_client_goes_on_behind_its_cursor() -> Result<(), Box<dyn Error>> {
    publish(
        STREAM,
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
          assert.deepEqual(record, { kind: 'record', position: 0, id: first.id, key: 'cat', headers: { tenant: 'acme' }, payload: { total: 9007199254740993n } });
          const behind = next(live);
          const [{ cut }] = await observer`SELECT count(pg_terminate_backend(pid))::int AS cut FROM pg_stat_activity WHERE query ILIKE 'listen%' AND datname = current_database()`;
          assert.equal(cut, 1);
          const second = await submit('b');
          assert.equal((await behind).id, second.id);
          await live.return();
          for (const [options, expected] of [[{ after: cursor }, [second.id]], [{ from: 'start' }, [first.id, second.id]], [{ from: 1 }, [second.id]]]) {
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
        LOCAL,
        "const database = { poolUrl: url, readUrl: `${url}?application_name=reader` };
          await using reader = postgres(database.readUrl);
          const asked = [];
          const connect = address => {
              asked.push(address);
              return (address === url ? sql : reader).begin;
          };
          await sql`INSERT INTO orders (id) VALUES (29)`;
          const position = await currentPosition(sql, database);
          const list = tx => tx`SELECT id, current_setting('transaction_isolation') AS isolation FROM orders`;
          const read = (at, effect = list) => readAfter(connect, database, at, { timeout: 200 }, effect);
          assert.deepEqual([...await read(position)], [{ id: 29, isolation: 'repeatable read' }]);
          const later = position.replace(/[^/]+$/, 'FFFFFFFF');
          assert.deepEqual([...await read(later)], [{ id: 29, isolation: 'repeatable read' }]);
          assert.deepEqual(asked, [database.readUrl, database.readUrl, url]);
          await assert.rejects(read(position, tx => tx`INSERT INTO orders (id) VALUES (30)`), { code: '25006' });
          assert.deepEqual(await orders(), [{ id: 29 }]);",
    )
    .await
}
