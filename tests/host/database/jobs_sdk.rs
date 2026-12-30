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
use zirbana_jobs_tests::postgres::{installed, local};
use zirbana_postgres_tests::{SharedServer, until};

// --- [FIXTURES] ------------------------------------------------------------------------

const PATIENCE: Duration = Duration::from_secs(30);
const QUEUE: &str = "uploads";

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
from psycopg import AsyncConnection
from zirbana.connections import QueueReceiver
from zirbana.engine import Engine
from zirbana.jobs import EffectApplied, Failed, work

url, executable, folder = sys.argv[1:]

async def handle(job):
    def invoice(key):
        return Path(folder) / f'{job.idempotency_key(\"order\")}.{key}'

    async def quote(_, tx):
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
                paid = await job.step('order', lambda steps: steps.step_external('charge', lookup, charge))
                await job.complete_in_transaction(connection, settle)

queue = QueueReceiver(store='postgres', url=url, pool_url=url, name='uploads', tls=False)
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
WorkOptions options = new() { Retry = new() { Initial = TimeSpan.FromMilliseconds(10) } };
await new Engine { Executable = args[1] }.WorkAsync(queue, async (job, cancelled) =>
{
    if (job.Payload.GetProperty("kind").GetString() == "reject") return Outcome.Failed("no such upload");
    if (job.Payload.GetProperty("kind").GetString() == "settle") return Outcome.Completed;
    await using NpgsqlConnection connection = new((string)queue.ConnectionString);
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

// --- [TESTS] ---------------------------------------------------------------------------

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
    let server = SharedServer::of_this_run()?;
    let pool = installed(&server, language, &[local(QUEUE)]).await?;
    sqlx::raw_sql("CREATE TABLE ledger (amount integer)").execute(&pool).await?;
    for kind in ["settle", "reject", "steps"] {
        Schema::default().queue(QUEUE).typed().send(&pool, &NewJob::new(&json!({ "kind": kind }))?).await?;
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
         FROM jobs.workflow_step c LEFT JOIN jobs.workflow_step p ON (p.job, p.step) = (c.job, c.parent) WHERE c.kind = 'effect'",
    )
    .fetch_all(&pool)
    .await?;
    let (key, paid) = reservations.into_iter().exactly_one()?;
    let invoice = fs_err::read_dir(invoices.path())?.exactly_one().map_err(|_| "expected one invoice")??.path();
    assert_eq!(invoice, invoices.path().join(key));
    assert_eq!(fs_err::read_to_string(invoice)?, format!("{paid}\n"));
    assert_eq!(sqlx::query_scalar::<_, i32>("SELECT amount FROM ledger ORDER BY amount").fetch_all(&pool).await?, [-7, 7]);
    Ok(server.drop_database(&pool).await?)
}
