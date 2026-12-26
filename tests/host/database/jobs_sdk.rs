use core::error::Error;
use core::time::Duration;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;

use itertools::Itertools;
use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::json;
use sqlx::ConnectOptions;
use tempfile::TempDir;
use tokio::process::Command;
use tokio::time::timeout;
use zirbana_jobs::NewJob;
use zirbana_jobs::postgres::schema::Schema;

use super::queue::{installed, local, remote};
use super::server::until;
use crate::support::shared;

// --- [FIXTURES] ------------------------------------------------------------------------

const LOCAL: (&str, &str) = ("uploads", "jobs.job");
const PATIENCE: Duration = Duration::from_secs(30);
const REMOTE: (&str, &str) = ("transcoded", "jobs.outbox");

const TYPESCRIPT: &[&str] = &[
    "node",
    "--input-type=module",
    "--eval",
    "import { appendFileSync, readFileSync } from 'node:fs';
import postgres from 'postgres';
import { Engine } from 'zirbana/engine';
import { work } from 'zirbana/jobs';

const [url, executable, folder] = process.argv.slice(1);
await using sql = postgres(url);
await work({ role: 'receiver', name: 'uploads', url, poolUrl: url }, async job => {
    if (job.payload.kind === 'reject') return { failed: { reason: 'no such upload' } };
    if (job.payload.kind === 'settle') return;
    const invoice = key => `${folder}/${job.idempotencyKey('order')}.${key}`;
    const amount = await job.stepInTransaction('quote', sql.begin, async tx => {
        const [quote] = await tx`INSERT INTO ledger VALUES (7) RETURNING amount`;
        return quote.amount;
    });
    const lookup = key => ({ result: Number(readFileSync(invoice(key), 'utf8')) });
    const paid = await job.step('order', () => job.stepExternal('charge', lookup, key => {
        appendFileSync(invoice(key), `${amount}\\n`);
        if (job.attempt === 1) process.kill(process.pid, 'SIGKILL');
        return { result: amount };
    }));
    await job.completeInTransaction(sql.begin, tx => tx`INSERT INTO ledger VALUES (${-paid})`);
}, { engine: new Engine({ executable }), retry: { initial: '10ms' } });",
    "--",
];
const PYTHON: &[&str] = &[
    concat!(env!("CARGO_MANIFEST_DIR"), "/../.venv/bin/python"),
    "-B",
    "-c",
    "import asyncio, os, signal, sys
from datetime import timedelta
from pathlib import Path
from types import SimpleNamespace
from psycopg import AsyncConnection
from zirbana.engine import Engine
from zirbana.jobs import EffectApplied, Failed, work

url, executable, folder = sys.argv[1:]

async def handle(job):
    def invoice(key):
        return Path(folder) / f'{job.idempotency_key(\"order\")}.{key}'

    async def quote(tx):
        row = await tx.execute('INSERT INTO ledger VALUES (7) RETURNING amount')
        return (await row.fetchone())[0]

    async def lookup(key, receipt):
        return EffectApplied(int(invoice(key).read_text()))

    async def charge(key):
        with invoice(key).open('a') as record:
            print(amount, file=record)
        if job.attempt == 1:
            os.kill(os.getpid(), signal.SIGKILL)
        return EffectApplied(amount)

    async def settle(tx):
        await tx.execute('INSERT INTO ledger VALUES (%s)', (-paid,))

    match job.payload['kind']:
        case 'reject':
            return Failed('no such upload')
        case 'steps':
            async with await AsyncConnection.connect(url) as connection:
                amount = await job.step_in_transaction('quote', connection, quote)
                paid = await job.step('order', lambda: job.step_external('charge', lookup, charge))
                await job.complete_in_transaction(connection, settle)

queue = SimpleNamespace(role='receiver', name='uploads', url=url, pool_url=url)
asyncio.run(work(queue, handle, engine=Engine(executable=executable), retry={'initial': timedelta(milliseconds=10)}))",
];

const CSHARP: &[&str] = &["dotnet", "bin/Debug/net11.0/Worker.dll"];
const CSHARP_FILES: [(&str, &str); 2] = [
    (
        "Worker.csproj",
        concat!(
            r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>net11.0</TargetFramework><ImplicitUsings>enable</ImplicitUsings></PropertyGroup>
            <ItemGroup><PackageReference Include="Npgsql" Version="11.0.0" /><ProjectReference Include=""#,
            env!("CARGO_MANIFEST_DIR"),
            r#"/../sdks/dotnet/Zirbana.Engine/Zirbana.Engine.csproj" /></ItemGroup></Project>"#
        ),
    ),
    (
        "Program.cs",
        r#"using System.Data.Common;
using System.Diagnostics;
using System.Runtime.InteropServices;
using Npgsql;
using Zirbana;

QueueConnection queue = new("postgres", args[0], args[0], "uploads", false);
using CancellationTokenSource stop = new();
using PosixSignalRegistration drain = PosixSignalRegistration.Create(PosixSignal.SIGTERM, signal => { signal.Cancel = true; stop.Cancel(); });
WorkOptions options = new() { Retry = new(Initial: TimeSpan.FromMilliseconds(10)) };
await new Engine { Executable = args[1] }.WorkAsync(queue, async (job, cancelled) =>
{
    if (job.Payload.GetProperty("kind").GetString() == "reject") return Outcome.Failed("no such upload");
    if (job.Payload.GetProperty("kind").GetString() == "settle") return Outcome.Completed;
    await using NpgsqlConnection connection = new(queue.ConnectionString);
    await connection.OpenAsync(cancelled);
    async Task<int> Post(DbTransaction transaction, int value)
    {
        await using DbCommand command = connection.CreateCommand();
        command.Transaction = transaction;
        command.CommandText = "INSERT INTO ledger VALUES ($1) RETURNING amount";
        command.Parameters.Add(new NpgsqlParameter<int> { TypedValue = value });
        return Convert.ToInt32(await command.ExecuteScalarAsync(cancelled));
    }
    string Invoice(string key) => Path.Combine(args[2], $"{job.IdempotencyKey("order")}.{key}");
    int amount = await job.StepInTransactionAsync<int>("quote", connection, tx => Post(tx, 7));
    int paid = await job.StepAsync("order", () => job.StepExternalAsync<int>("charge",
        async (key, _) => new EffectOutcome<int>.Applied(int.Parse(await File.ReadAllTextAsync(Invoice(key), cancelled))),
        async key =>
        {
            await File.AppendAllTextAsync(Invoice(key), $"{amount}\n", cancelled);
            if (job.Attempt == 1) Process.GetCurrentProcess().Kill();
            return new EffectOutcome<int>.Applied(amount);
        }));
    await job.CompleteInTransactionAsync(connection, tx => Post(tx, -paid));
    return Outcome.Completed;
}, options, stop.Token);
"#,
    ),
];

async fn publish((queue, table): (&str, &str), body: &str) -> Result<(), Box<dyn Error>> {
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
    let server = shared::postgres().await?;
    let pool = installed(&server, queue, &[local(LOCAL.0), remote(REMOTE.0)]).await?;
    let mut url = pool.connect_options().to_url_lossy();
    url.set_query(None);
    let mut node = Command::new("node");
    node.args(["--input-type=module", "--eval", &app, "--", url.as_str(), queue, table]).current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/typescript/zirbana"));
    node.kill_on_drop(true).status().await?.exit_ok()?;
    Ok(server.dropped(&pool).await?)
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
          const first = await submit('acme');
          assert.deepEqual(await submit('other', { delay: '1 hour' }), first);
          assert.deepEqual(await orders(), [{ id: 29 }]);
          assert.deepEqual(await messages(), [{ id: first.id, queue: name, message: { orderId: 29, tenantId: 'acme' }, headers: { tenantId: 'acme' } }]);
          const lease = () => observer`SELECT id, delivery FROM jobs.lease(${name}, ARRAY(SELECT uuidv7() FROM generate_series(1, 2)), 5, '1 minute', NULL)`;
          const [job] = await lease();
          assert.equal(job?.id, first.id);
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

#[rstest]
#[case::typescript("typescript", TYPESCRIPT)]
#[case::python("python", PYTHON)]
#[case::csharp("csharp", CSHARP)]
#[tokio::test]
async fn a_killed_worker_resumes_after_its_last_recorded_step_and_every_job_ends_once(#[case] language: &str, #[case] command: &[&str]) -> Result<(), Box<dyn Error>> {
    let (program, arguments) = command.split_first().ok_or("a program")?;
    let (folder, sdk) = (TempDir::new()?, Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks")));
    let invoices = TempDir::new_in(folder.path())?;
    let home = if command == CSHARP { folder.path().to_owned() } else { sdk.join("typescript/zirbana") };
    if command == CSHARP {
        CSHARP_FILES.into_iter().try_for_each(|(file, text)| fs_err::write(folder.path().join(file), text))?;
        Command::new("dotnet").args(["build", "--nologo", "--disable-build-servers"]).current_dir(folder.path()).status().await?.exit_ok()?;
    }
    let server = shared::postgres().await?;
    let pool = installed(&server, language, &[local(LOCAL.0)]).await?;
    sqlx::raw_sql("CREATE TABLE ledger (amount integer)").execute(&pool).await?;
    for kind in ["settle", "reject", "steps"] {
        Schema::default().send(&pool, LOCAL.0, &NewJob::new(&json!({ "kind": kind }))?).await?;
    }
    let mut url = pool.connect_options().to_url_lossy();
    url.set_query(None);
    let worker = || {
        let mut started = Command::new(program);
        started.args(arguments).args([url.as_str(), env!("CARGO_BIN_EXE_zirbana")]).arg(invoices.path());
        started.current_dir(&home).env("PYTHONPATH", sdk.join("python/zirbana/python")).stdin(Stdio::null()).kill_on_drop(true).spawn()
    };
    let killed = timeout(PATIENCE, worker()?.wait()).await??;
    assert_eq!(killed.signal(), Some(Signal::KILL.as_raw()), "the first worker dies in the middle of its job");

    let mut second = worker()?;
    until(&pool, "(SELECT count(*) = 3 FROM jobs.job WHERE finished_at IS NOT NULL)").await?;
    kill_process(second.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the second worker ended by itself")?, Signal::TERM)?;
    assert!(timeout(PATIENCE, second.wait()).await??.success(), "SIGTERM drains the worker");

    let ended = sqlx::query_as::<_, (String, String, Option<String>, i32)>(
        "SELECT message->>'kind', outcome::text, CASE WHEN outcome <> 'done' THEN failure END, attempt FROM jobs.job ORDER BY enqueued_at, id",
    )
    .fetch_all(&pool)
    .await?;
    let row = |kind: &str, outcome: &str, failure: Option<&str>, attempt| (kind.to_owned(), outcome.to_owned(), failure.map(str::to_owned), attempt);
    assert_eq!(ended, [row("settle", "done", None, 1), row("reject", "failed", Some("no such upload"), 1), row("steps", "done", None, 2)]);
    let reservations = sqlx::query_as::<_, (String, i32)>(
        "SELECT md5(c.job::text || '/key:' || p.name)::uuid::text || '.' || c.step::text, c.result::int
         FROM jobs.workflow_step c LEFT JOIN jobs.workflow_step p ON (p.job, p.step) = (c.job, c.parent) WHERE c.external",
    )
    .fetch_all(&pool)
    .await?;
    let (key, paid) = reservations.into_iter().exactly_one()?;
    let invoice = fs_err::read_dir(invoices.path())?.exactly_one().map_err(|_| "expected one invoice")??.path();
    assert_eq!(invoice, invoices.path().join(key));
    assert_eq!(fs_err::read_to_string(invoice)?, format!("{paid}\n"));
    assert_eq!(sqlx::query_scalar::<_, i32>("SELECT amount FROM ledger ORDER BY amount").fetch_all(&pool).await?, [-7, 7]);
    Ok(server.dropped(&pool).await?)
}
