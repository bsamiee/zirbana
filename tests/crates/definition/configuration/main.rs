#![feature(default_field_values)]

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::app::App;
use zirbana_configuration::{Library, ProjectError, Target};

// --- [MODULES] -------------------------------------------------------------------------

mod discovery;
#[cfg(feature = "postgres")]
mod queries;
mod reading;

// --- [VALUES] --------------------------------------------------------------------------

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
const DOTNET_FRAMEWORK: &str = "net11.0";
const SHARED_CSHARP: &str = concat!(
    r#"<ItemGroup><Compile Include=""#,
    env!("CARGO_MANIFEST_DIR"),
    r#"/csharp/Reading.cs" /><Compile Include=""#,
    env!("CARGO_MANIFEST_DIR"),
    r#"/../../../sdks/dotnet/Zirbana/Connections.g.cs" /><Compile Include=""#,
    env!("CARGO_MANIFEST_DIR"),
    r#"/../../../sdks/dotnet/Zirbana/Jobs.cs" /></ItemGroup>"#
);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("`{}` ended {status}: {printed}", program.display())]
    Ended { program: PathBuf, status: ExitStatus, printed: String },
    #[error(transparent)]
    Placed(#[from] ProjectError),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[cfg(feature = "postgres")]
    #[error(transparent)]
    Queried(#[from] zirbana_configuration::queries::QueryError),
    #[error("`{}` takes no app file", project.display())]
    Unplaced { project: PathBuf },
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn run_command(command: &mut Command) -> Result<String, Failure> {
    let output = command.output()?;
    let printed = [output.stdout, output.stderr].map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).concat();
    if output.status.success() { Ok(printed) } else { Err(Failure::Ended { program: command.get_program().into(), status: output.status, printed }) }
}

const fn extension(target: Target) -> &'static str {
    match target {
        Target::TypeScript => "ts",
        Target::JavaScript => "js",
        Target::Python => "py",
        Target::Rust { .. } => "rs",
        Target::CSharp { .. } => "cs",
    }
}

fn write_apps(folder: &Path, target: Target, apps: &[App]) -> io::Result<()> {
    apps.iter().try_for_each(|app| fs_err::write(folder.join(app.id.name().to_string()).with_extension(extension(target)), target.render(app)))
}

fn write_csproj(project: &Path, output: &str, configuration: &str) -> io::Result<()> {
    fs_err::write(
        project,
        format!(
            r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>{DOTNET_FRAMEWORK}</TargetFramework><OutputType>{output}</OutputType>
        <ImplicitUsings>enable</ImplicitUsings><Nullable>enable</Nullable><NuGetAudit>false</NuGetAudit></PropertyGroup>{configuration}</Project>"#,
        ),
    )
}

fn build_dotnet(project: &Path) -> Result<Command, Failure> {
    let folder = project.with_file_name("");
    let mut build = Command::new("dotnet");
    build.args(["build", "--disable-build-servers", "--nologo", "-warnaserror"]).arg(project);
    let environment = [("DOTNET_CLI_HOME", folder.clone()), ("NUGET_PACKAGES", folder.join(".nuget/packages")), ("NUGET_HTTP_CACHE_PATH", folder.join(".nuget/http"))];
    run_command(build.envs(environment).env("DOTNET_NOLOGO", "1").env("DOTNET_CLI_TELEMETRY_OPTOUT", "1"))?;
    let mut program = Command::new("dotnet");
    program.arg(folder.join("bin/Debug").join(DOTNET_FRAMEWORK).join(project.with_extension("dll").file_name().unwrap_or_default()));
    Ok(program)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::typescript(
    Target::TypeScript,
    r#"import { getDb, getInbox, resources, type Identity, type Queue, type RelationalDatabase } from "./server.ts";
import { resources as published } from "./guide.ts";

const { api, jobs, login, peer, retries, sent } = resources();
const db = getDb();
const reached = (database: RelationalDatabase): string => `${database.host}:${database.port}`;
export const read: readonly [string, number, boolean, number, string, Identity, "sender", "receiver", "private", number] = [
    reached(db), db.port, db.tls, retries, login.clientSecret, login, sent.role, getInbox().role, jobs.role, peer.port,
];
// @ts-expect-error
db.port = 1;
// @ts-expect-error
export const received: Queue = getInbox();
// @ts-expect-error
export const anonymous: string = api.clientId;
// @ts-expect-error
export const leaked: string = published({}).login.clientSecret;
// @ts-expect-error
export const shared: string = published({}).db.password;
"#
)]
#[case::python(
    Target::Python,
    r#"from typing import Literal

import guide
from server import Identity, Queue, RelationalDatabase, fixtures, get_db, get_inbox, resources

found = resources()
db = get_db()
record: type[RelationalDatabase] = fixtures.db.record
read: tuple[str, int, bool, int, str, Literal["sender"], Literal["receiver"], int] = (
    db.pool_url, db.port, db.tls, found.retries, found.login.client_secret, found.sent.role, get_inbox().role, found.peer.port,
)
api: Identity = found.api
db.port = 1  # ty: ignore[invalid-assignment]
received: Queue = get_inbox()  # ty: ignore[invalid-assignment]
found.api.client_id  # ty: ignore[missing-attribute]
guide.resources({}).login.client_secret  # ty: ignore[missing-attribute]
guide.resources({}).db.password  # ty: ignore[missing-attribute]
"#
)]
fn app_code_is_checked_against_the_types_of_what_it_reads(#[case] target: Target, #[case] consumer: &str) -> Result<(), Failure> {
    let project = TempDir::new()?;
    let apps = reading::app_definitions()?.into_iter().filter(|app| ["server", "guide"].contains(&app.id.name().as_ref())).collect::<Vec<_>>();
    write_apps(project.path(), target, &apps)?;
    fs_err::write(project.path().join("consumer").with_extension(extension(target)), consumer)?;
    let root = Path::new(ROOT);
    if target == Target::Python {
        return run_command(Command::new("ty").args(["check", "--project", ROOT, "--extra-search-path"]).arg(project.path()).arg(project.path())).map(drop);
    }
    let config = json!({ "extends": root.join("tests/fixtures/tsconfig.json"), "compilerOptions": { "isolatedDeclarations": true, "declaration": true } });
    fs_err::write(project.path().join("tsconfig.json"), config.to_string())?;
    fs_err::write(project.path().join("package.json"), r#"{ "type": "module" }"#)?;
    run_command(Command::new(root.join("node_modules/.bin/tsc")).arg("-p").arg(project.path())).map(drop)
}

#[rstest]
#[case::typescript(
    Target::TypeScript,
    r#"import { send, work, type Transaction } from "zirbana/jobs";
import { getInbox, getReceipts, type ReceiptsMessage } from "./orders.ts";

declare const transaction: Transaction;
const receipt: ReceiptsMessage = { id: 7, lines: [{ name: "pen" }], state: "open" };
await send(transaction, getReceipts(), receipt);
await send(transaction, getReceipts(), { ...receipt, id: 9007199254740993n, amounts: [2.5, 9007199254740993n], ledger: 9007199254740993n });
await work(getInbox(), (job) => {
    const identifier = BigInt(job.payload.id);
    const first: string | undefined = job.payload.lines[0]?.name;
    if (first === undefined || identifier < 0n) return "failed";
});
// @ts-expect-error
await send(transaction, getReceipts(), { id: "7", lines: [], state: "open" });
// @ts-expect-error
await work(getInbox(), (job) => void job.payload.total);
"#
)]
#[case::python(
    Target::Python,
    r#"from json import dumps
from typing import Literal
from orders import ReceiptsMessage, get_inbox, get_origin, get_receipts, resources
from psycopg import AsyncConnection
from zirbana.jobs import Job, send, work


async def handle(job: Job[ReceiptsMessage]) -> None:
    first: str = job.payload["lines"][0]["name"]
    job.payload["total"]  # ty: ignore[invalid-typed-dict-key]


async def main(connection: AsyncConnection) -> None:
    receipt: ReceiptsMessage = {"id": 7, "lines": [{"name": "pen", "None": False}], "state": "open"}
    sender: Literal["sender"] = get_receipts().role
    receiver: Literal["receiver"] = resources().inbox.role
    connection_info: tuple[str, bool] = (get_inbox().store, get_receipts().tls)
    await send(connection, get_receipts(), receipt)
    await send(connection, get_origin(), None)
    await send(connection, get_receipts(), "pen")  # ty: ignore[no-matching-overload]
    await work(get_inbox(), handle)


properties = ("STORE", "URL", "POOL_URL", "NAME", "APP", "TLS")
values = {f"ZIRBANA_{key}_{name}": "false" if name == "TLS" else f"ZIRBANA_{key}_{name}" for key in ("EVENTS", "INBOX", "ORIGIN", "RECEIPTS") for name in properties}
found = resources(values)
assert (found.inbox, found.origin, found.receipts) == (get_inbox(values), get_origin(values), get_receipts(values))
outgoing: ReceiptsMessage = {
    "id": 9007199254740993, "state": "open",
    "lines": [{"name": found.inbox.name, "None": found.inbox.tls}, {"name": found.origin.name}, {"name": found.receipts.name}],
}
print(dumps(outgoing))
"#
)]
#[case::csharp(
    Target::CSharp { library: Library::Referenced },
    r#"using System.Text.Json;
using Zirbana;
using Zirbana.OrdersApp;

ResourceValues found = Resources.Load(static name => name.EndsWith("_TLS", StringComparison.Ordinal) ? "false" : name);
MessageConnection<QueueReceiverConnection, ReceiptsMessage> inbox = found.Inbox;
MessageConnection<QueueConnection, string?> origin = found.Origin;
ReceiptsMessage receipt = new()
{
    Id = 9007199254740993, State = "open",
    Lines = [new() { Name = inbox.Name, None = inbox.Connection.Tls }, new() { Name = origin.Name }, new() { Name = found.Receipts.Name }],
};
Console.Write(JsonSerializer.Serialize(receipt));
"#
)]
fn a_message_type_reaches_the_code_that_sends_and_the_code_that_receives(#[case] target: Target, #[case] consumer: &str) -> Result<(), Failure> {
    let line = json!({ "type": "object", "properties": { "name": { "type": "string" }, "None": { "type": "boolean" } }, "required": ["name"] });
    let receipt = json!({
        "type": "object",
        "description": "Receipt of one \"order\", */ & <all>",
        "properties": {
            "id": { "type": "integer" }, "lines": { "type": "array", "items": line }, "note": { "type": "string" }, "state": { "enum": ["open", "paid"] },
            "amounts": { "type": "array", "items": { "type": "number" } }, "ledger": { "const": 9_007_199_254_740_993_i64 }
        },
        "required": ["id", "lines", "state"]
    });
    let event = json!({ "anyOf": [{ "const": 1 }, { "type": "object", "properties": { "read-at": { "type": "number" }, "to string": { "type": "boolean" } } }] });
    let orders = serde_path_to_error::deserialize::<_, App>(json!({
        "id": "app:orders",
        "source": { "node": { "path": "orders" } },
        "resources": {
            "events": { "stream": { "message": event } },
            "inbox": { "receive": { "queue": { "name": "receipts", "message": receipt } } },
            "origin": { "queue": { "message": { "oneOf": [{ "type": "string" }, { "type": "null" }] } } },
            "receipts": { "queue": { "name": "receipts", "message": receipt } }
        }
    }))?;
    let (project, root) = (TempDir::new()?, Path::new(ROOT));
    write_apps(project.path(), target, &[orders])?;
    let program = project.path().join("consumer").with_extension(extension(target));
    fs_err::write(&program, consumer)?;
    let printed = match target {
        Target::Python => {
            let packages = root.join("sdks/python/zirbana/python");
            run_command(Command::new("ty").args(["check", "--project", ROOT, "--extra-search-path"]).arg(&packages).arg("--extra-search-path").arg(project.path()).arg(project.path()))?;
            run_command(Command::new("python3").arg("-B").arg(program).env("PYTHONPATH", packages))?
        }
        Target::CSharp { .. } => {
            let file = project.path().join("Orders.csproj");
            write_csproj(&file, "Exe", SHARED_CSHARP)?;
            run_command(&mut build_dotnet(&file)?)?
        }
        _ => {
            let options = json!({ "types": ["node"], "typeRoots": [root.join("node_modules/@types")], "paths": { "zirbana/jobs": [root.join("sdks/typescript/zirbana/jobs.ts")] } });
            fs_err::write(project.path().join("tsconfig.json"), json!({ "extends": root.join("tests/fixtures/tsconfig.json"), "compilerOptions": options }).to_string())?;
            fs_err::write(project.path().join("package.json"), r#"{ "type": "module" }"#)?;
            return run_command(Command::new(root.join("node_modules/.bin/tsc")).arg("-p").arg(project.path())).map(drop);
        }
    };
    let expected = json!({
        "id": 9_007_199_254_740_993_i64, "state": "open",
        "lines": [{"name": "ZIRBANA_INBOX_NAME", "None": false}, {"name": "ZIRBANA_ORIGIN_NAME"}, {"name": "ZIRBANA_RECEIPTS_NAME"}]
    });
    assert_eq!(zirbana::decoding::read::<Value>(printed.as_bytes())?, expected);
    Ok(())
}

#[test]
fn csharp_connection_strings_keep_each_address_and_the_options_of_its_url() -> Result<(), Failure> {
    const PROGRAM: &str = r#"
using System.Data.Common;
using System.Text.Json;
using Zirbana;

RelationalDatabaseConnection remote = new("", 1, "", "", "",
    "postgresql://portfolio%40owner:hush%3Adb%3Bpart@primary.example.test:5544/portfolio%2Ddb?options=-c%20search_path%3Dbilling",
    "", "postgresql://readonly:hush%40read@replica.example.test:5546/portfolio%2Ddb?sslmode=verify-ca&application_name=reports+jobs%3D%22night%22&channel_binding=require&unknown=1", true);
QueueReceiverConnection local = new("postgres", "", "postgresql://local:@[::1]/portfolio", "uploads", false);
string[] stated = [remote.ConnectionString, remote.ReadConnectionString, local.PoolConnectionString];
Console.Write(JsonSerializer.Serialize(stated.Select(text =>
{
    DbConnectionStringBuilder parsed = new() { ConnectionString = text };
    return parsed.Keys.Cast<string>().ToDictionary(key => key.ToLowerInvariant(), key => parsed[key]);
})));
"#;
    let folder = TempDir::new()?;
    let project = folder.path().join("Strings.csproj");
    write_csproj(&project, "Exe", SHARED_CSHARP)?;
    fs_err::write(folder.path().join("Program.cs"), PROGRAM)?;
    let printed = run_command(&mut build_dotnet(&project)?)?;
    let want = json!([
        { "host": "primary.example.test", "port": "5544", "username": "portfolio@owner", "password": "hush:db;part", "database": "portfolio-db", "ssl mode": "VerifyFull",
          "options": "-c search_path=billing" },
        { "host": "replica.example.test", "port": "5546", "username": "readonly", "password": "hush@read", "database": "portfolio-db", "ssl mode": "VerifyCA",
          "application name": "reports+jobs=\"night\"", "channel binding": "require" },
        { "host": "::1", "username": "local", "database": "portfolio", "ssl mode": "Disable", "no reset on close": "True" }
    ]);
    assert_eq!(zirbana::decoding::read::<Value>(printed.as_bytes())?, want);
    Ok(())
}
