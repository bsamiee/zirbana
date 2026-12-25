use core::num::NonZero;
use std::io;

use rstest::rstest;
use sqlx::ConnectOptions;
use tempfile::TempDir;
use tokio::process::Command;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{DeadLetterCause, NewJob};

use super::worker::{Failed, on, stored};

// --- [FIXTURES] ------------------------------------------------------------------------

const LOCAL: (&str, &str) = ("uploads", "jobs.job");
const REMOTE: (&str, &str) = ("transcoded", "jobs.outbox");

async fn publish((queue, table): (&str, &str), body: &str) -> Result<(), Failed> {
    let app = [
        "import assert from 'node:assert/strict';
        import postgres from 'postgres';
        import { send } from 'zirbana/jobs';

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
    Box::pin(on(queue, async |server| {
        stored(server, queue, async |pool| {
            let mut url = pool.connect_options().to_url_lossy();
            url.set_query(None);
            Command::new("node")
                .args(["--input-type=module", "--eval", &app, "--", url.as_str(), queue, table])
                .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/typescript/zirbana"))
                .kill_on_drop(true)
                .status()
                .await?
                .exit_ok()
                .map_err(io::Error::other)?;
            Ok(())
        })
        .await
    }))
    .await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::local(LOCAL)]
#[case::outbox(REMOTE)]
#[tokio::test]
async fn the_order_and_its_send_share_commit_savepoint_and_rollback(#[case] queue: (&str, &str)) -> Result<(), Failed> {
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
async fn retrying_checkout_keeps_the_original_receipt_and_delivery_until_completion() -> Result<(), Failed> {
    publish(
        LOCAL,
        "const submit = (tenantId, delay) => sql.begin(async tx => {
              await tx`INSERT INTO orders (id) VALUES (29) ON CONFLICT DO NOTHING`;
              return send(tx, queue, { orderId: 29, tenantId }, { key: 'order-29', headers: { tenantId }, delay });
          });
          const first = await submit('acme');
          assert.deepEqual(await submit('other', '1 hour'), first);
          assert.deepEqual(await orders(), [{ id: 29 }]);
          assert.deepEqual(await messages(), [{ id: first.id, queue: name, message: { orderId: 29, tenantId: 'acme' }, headers: { tenantId: 'acme' } }]);
          const lease = () => observer`SELECT id, delivery FROM jobs.lease(${name}, ARRAY(SELECT uuidv7() FROM generate_series(1, 2)), 5, '1 minute', NULL)`;
          const [job] = await lease();
          assert.equal(job?.id, first.id);
          await observer`SELECT jobs.complete(${first.id}, ${job.delivery})`;
          const next = await submit('other');
          assert.notEqual(next.id, first.id);
          assert.deepEqual((await lease()).map(job => job.id), [next.id]);",
    )
    .await
}

#[tokio::test]
async fn a_delay_holds_only_its_own_job_and_a_negative_delay_aborts_the_order() -> Result<(), Failed> {
    publish(
        LOCAL,
        "const submit = (id, delay) => sql.begin(async tx => {
              await tx`INSERT INTO orders (id) VALUES (${id})`;
              return send(tx, queue, { id }, { delay });
          });
          await assert.rejects(submit(17, '-1 second'), { code: 'JB003' });
          const delayed = await submit(17, '1 hour');
          const due = await submit(29);
          assert.deepEqual([...await observer`SELECT id FROM jobs.lease(${name}, ARRAY(SELECT uuidv7() FROM generate_series(1, 2)), 5, '1 minute', NULL)`], [due]);
          const held = await observer`
              SELECT id, visible_at BETWEEN enqueued_at + interval '1 hour' AND clock_timestamp() + interval '1 hour' AS on_time
              FROM jobs.job WHERE id <> ${due.id}
          `;
          assert.deepEqual([...held], [{ ...delayed, on_time: true }]);",
    )
    .await
}

#[rstest]
#[case::pascal("{ transform: { ...postgres.pascal, json: true } }", "{ order_id: 29 }")]
#[case::custom_json("{ types: { json: { to: 114, from: [114, 3802], serialize: value => JSON.stringify({ json: value }), parse: JSON.parse } } }", "{ json: { orderId: 29 } }")]
#[case::unprepared("{ prepare: false }", "{ orderId: 29 }")]
#[tokio::test]
async fn client_options_apply_to_app_data_and_leave_the_message_and_receipt_intact(#[case] options: &str, #[case] details: &str) -> Result<(), Failed> {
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
async fn a_lease_preserves_json_types_even_when_text_looks_like_json() -> Result<(), Failed> {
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
               SELECT id, json_typeof(message) AS kind, message, headers FROM jobs.lease(${name}, ARRAY(SELECT uuidv7() FROM generate_series(1, ${inputs.length + 1})), 5, '1 minute', NULL)
           `;
           assert.deepEqual(new Set(delivered), new Set(expected));"#,
    )
    .await
}

#[rstest]
#[case::local(LOCAL)]
#[case::outbox(REMOTE)]
#[tokio::test]
async fn unsafe_numbers_leave_the_order_open_for_an_exact_retry(#[case] queue: (&str, &str)) -> Result<(), Failed> {
    publish(
        queue,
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

#[rstest]
#[case::local(LOCAL)]
#[case::outbox(REMOTE)]
#[tokio::test]
async fn values_outside_jsonb_abort_the_order_at_either_destination(#[case] queue: (&str, &str)) -> Result<(), Failed> {
    publish(
        queue,
        r"const submit = (id, note) => sql.begin(async tx => {
              await tx`INSERT INTO orders (id) VALUES (${id})`;
              return send(tx, queue, { id, note });
          });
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
async fn a_job_a_csharp_handler_rejects_is_kept_after_one_attempt_with_its_reason() -> Result<(), Failed> {
    const PROJECT: &str = concat!(
        r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>net11.0</TargetFramework><ImplicitUsings>enable</ImplicitUsings><UseAppHost>false</UseAppHost></PropertyGroup>
        <ItemGroup><ProjectReference Include=""#,
        env!("CARGO_MANIFEST_DIR"),
        r#"/../sdks/dotnet/Zirbana.Engine/Zirbana.Engine.csproj" /></ItemGroup></Project>"#
    );
    const WORKER: &str = r#"using Zirbana;

QueueConnection queue = new("postgres", args[1], args[1], args[2], false);
using CancellationTokenSource stop = new();
await new Engine { Executable = args[0] }.WorkAsync(queue, async (job, cancelled) =>
{
    if (job.Payload.GetString() == "paid") return Outcome.Failed("order 29 is paid");
    await stop.CancelAsync();
    return Outcome.Completed;
}, stopping: stop.Token);
"#;
    let (queue, _) = LOCAL;
    let folder = TempDir::new()?;
    fs_err::write(folder.path().join("Worker.csproj"), PROJECT)?;
    fs_err::write(folder.path().join("Program.cs"), WORKER)?;
    Box::pin(on("rejected", async |server| {
        stored(server, "rejected", async |pool| {
            let schema = Schema::default();
            let rejected = schema.send(pool, queue, &NewJob::new(&"paid")?).await?;
            schema.send(pool, queue, &NewJob::new(&"last")?).await?;
            let mut url = pool.connect_options().to_url_lossy();
            url.set_query(None);
            Command::new("dotnet")
                .args(["run", "--project"])
                .arg(folder.path())
                .args(["--", env!("CARGO_BIN_EXE_zirbana"), url.as_str(), queue])
                .kill_on_drop(true)
                .status()
                .await?
                .exit_ok()
                .map_err(io::Error::other)?;
            let letters = schema.dead_letters(pool, queue, NonZero::<u16>::MAX).await?;
            let kept = letters.iter().map(|letter| (letter.id, letter.attempt.get(), letter.cause, letter.failure.as_deref())).collect::<Vec<_>>();
            assert_eq!(kept, [(rejected, 1, DeadLetterCause::Failed, Some("order 29 is paid"))]);
            Ok(())
        })
        .await
    }))
    .await
}
