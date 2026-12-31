#![feature(default_field_values)]

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::{app::App, literal, project::Document};
use zirbana_configuration::{Inputs, Language, Library, ProjectError, Reader, RenderError};

// --- [MODULES] -------------------------------------------------------------------------

mod clients;
mod descriptions;
mod discovery;
mod host;
mod messages;
mod openapi;
mod protobuf;
mod queries;
mod reading;

// --- [VALUES] --------------------------------------------------------------------------

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
const DOTNET_FRAMEWORK: &str = "net11.0";
const PYTHON_PACKAGES: &str = "sdks/python/zirbana/python";
const SHARED_CSHARP: &str = concat!(r#"<ItemGroup><ProjectReference Include=""#, env!("CARGO_MANIFEST_DIR"), r#"/../../../sdks/dotnet/Zirbana/Zirbana.csproj" /></ItemGroup>"#);

const RUST: &str = r#"mod orders;

use orders::messages::{EventsMessage, EventsMessageMoved, EventsMessageMovedType, EventsMessageNode, ReceiptsMessage, ReceiptsMessageLinesItem, ReceiptsMessageState};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let found = orders::RESOURCES.read_from(|name| Some(if name.ends_with("_TLS") { "false" } else { name }.to_owned()))?;
    let line = |name: &str| ReceiptsMessageLinesItem { name: name.to_owned(), none: None };
    let receipt = ReceiptsMessage {
        id: 9_007_199_254_740_993,
        lines: vec![ReceiptsMessageLinesItem { none: Some(found.inbox.tls), ..line(&found.inbox.name) }, line(&found.origin.name), line(&found.receipts.name)],
        state: ReceiptsMessageState::Open,
        amounts: None,
        ledger: None,
        note: None,
    };
    let node = |label: &str| EventsMessageNode { label: label.to_owned(), next: None, children: None };
    let root = EventsMessageNode { next: Some(Box::new(node("b"))), children: Some(Vec::new()), ..node("a") };
    let moved = EventsMessageMoved { r#type: EventsMessageMovedType::Moved, read_at: Some(1.5), to_string: None, root: Some(root), others: [("visits".to_owned(), 3)].into() };
    let sent = (receipt, EventsMessage::Moved(moved));
    let received: (ReceiptsMessage, EventsMessage) = serde_json::from_str(&serde_json::to_string(&sent)?)?;
    assert_eq!(sent, received);
    println!("{}", serde_json::to_string(&received)?);
    Ok(())
}
"#;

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
    #[error("{_0:?}")]
    Refused(Vec<RenderError>),
    #[error("`{}` takes no app file", project.display())]
    Unplaced { project: PathBuf },
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn run_command(command: &mut Command) -> Result<String, Failure> {
    let output = command.output()?;
    let [printed, warned] = [output.stdout, output.stderr].map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    if output.status.success() { Ok(printed) } else { Err(Failure::Ended { program: command.get_program().into(), status: output.status, printed: [printed, warned].concat() }) }
}

fn type_checker(folder: &Path) -> Command {
    let mut checker = Command::new("ty");
    checker.args(["check", "--project", ROOT, "--extra-search-path"]).arg(Path::new(ROOT).join(PYTHON_PACKAGES)).arg("--extra-search-path").arg(folder).arg(folder);
    checker
}

const fn extension(language: Language) -> &'static str {
    match language {
        Language::TypeScript => "ts",
        Language::JavaScript => "js",
        Language::Python => "py",
        Language::Rust => "rs",
        Language::CSharp => "cs",
    }
}

fn document(apps: &[App]) -> Document { Document { apps: apps.to_vec(), ..Document::new(literal!(Name, "readers")) } }

fn write_files(folder: &Path, files: Vec<(PathBuf, String)>) -> io::Result<()> {
    files.into_iter().try_for_each(|(path, text)| {
        fs_err::create_dir_all(folder.join(&path).with_file_name(""))?;
        fs_err::write(folder.join(path), text)
    })
}

fn write_apps(folder: &Path, (language, library): (Language, Library), apps: &[App]) -> io::Result<()> {
    apps.iter().try_for_each(|app| {
        let name = app.id.name();
        let path = match language {
            Language::Python => format!("{name}/__init__.py"),
            Language::Rust => format!("{name}/mod.rs"),
            Language::CSharp => format!("{name}/Zirbana.g.cs"),
            Language::TypeScript | Language::JavaScript => format!("{name}.ts"),
        };
        let files = Reader { path: path.into(), language, library, .. }.render(&document(apps), app, Inputs { .. });
        write_files(folder, files.map_err(|refusals| io::Error::other(format!("{refusals:?}")))?)
    })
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
    Language::TypeScript,
    ["./server.ts", "zirbana/connections"],
    r#"import type { Endpoint, Identity, Queue, RelationalDatabase } from "<connections>";
import { fixtures, getDb, getInbox, resources } from "./server.ts";
import { resources as published } from "./guide.ts";

const { api, jobs, login, peer, retries, sent } = resources();
const db = getDb();
const reached = (database: RelationalDatabase): string => `${database.host}:${database.port}`;
export const read: readonly [string, number, boolean, string | null, number, string, Identity, "sender", "receiver", "private", number] = [
    reached(db), db.port, db.tls, db.authority, retries, login.clientSecret, login, sent.role, getInbox().role, jobs.role, peer.port,
];
export const leased: readonly [RelationalDatabase, Endpoint, RelationalDatabase] = [
    fixtures.db.read({}), fixtures.app.processes.web.read({}), fixtures.app.resources.db.read({}),
];
export const whole: readonly Queue[] = [fixtures.inbox.read({}), fixtures.sent.read({}), fixtures.jobs.read({})];
// @ts-expect-error
export const unconnected: string = fixtures.app.processes["order-worker"].read({}).host;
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
    Language::Python,
    ["server.connections", "zirbana.connections"],
    r#"from typing import Literal

import guide
from server import fixtures, get_db, get_inbox, resources
from <connections> import Endpoint, Identity, Queue, RelationalDatabase

found = resources()
db = get_db()
leased: tuple[RelationalDatabase, Endpoint, RelationalDatabase] = (
    fixtures.db.read({}), fixtures.app.processes.web.read({}), fixtures.app.resources.db.read({}),
)
whole: tuple[Queue, Queue, Queue] = (fixtures.inbox.read({}), fixtures.sent.read({}), fixtures.jobs.read({}))
read: tuple[str, int, bool, str | None, int, str, Literal["sender"], Literal["receiver"], int] = (
    db.pool_url, db.port, db.tls, db.authority, found.retries, found.login.client_secret, found.sent.role, get_inbox().role, found.peer.port,
)
api: Identity = found.api
fixtures.app.processes.order_worker.read({}).host  # ty: ignore[missing-attribute]
db.port = 1  # ty: ignore[invalid-assignment]
received: Queue = get_inbox()  # ty: ignore[invalid-assignment]
found.api.client_id  # ty: ignore[missing-attribute]
guide.resources({}).login.client_secret  # ty: ignore[missing-attribute]
guide.resources({}).db.password  # ty: ignore[missing-attribute]
"#
)]
fn app_code_is_checked_against_the_types_of_what_it_reads(
    #[case] language: Language,
    #[case] modules: [&str; 2],
    #[case] consumer: &str,
    #[values(Library::Embedded, Library::Referenced)] library: Library,
) -> Result<(), Failure> {
    let project = TempDir::new()?;
    let [embedded, referenced] = modules;
    let consumer = consumer.replace("<connections>", if library == Library::Embedded { embedded } else { referenced });
    let apps = reading::app_definitions()?.into_iter().filter(|app| ["server", "guide"].contains(&app.id.name().as_ref())).collect::<Vec<_>>();
    write_apps(project.path(), (language, library), &apps)?;
    fs_err::write(project.path().join("consumer").with_extension(extension(language)), consumer)?;
    let root = Path::new(ROOT);
    if language == Language::Python {
        return run_command(&mut type_checker(project.path())).map(drop);
    }
    let options = json!({ "isolatedDeclarations": true, "declaration": true, "paths": { "zirbana/*": [root.join("sdks/typescript/zirbana/*.ts")] } });
    let config = json!({ "extends": root.join("tests/fixtures/tsconfig.json"), "compilerOptions": options });
    fs_err::write(project.path().join("tsconfig.json"), config.to_string())?;
    fs_err::write(project.path().join("package.json"), r#"{ "type": "module" }"#)?;
    run_command(Command::new(root.join("node_modules/.bin/tsc")).arg("-p").arg(project.path())).map(drop)
}

#[rstest]
#[case::typescript(
    (Language::TypeScript, Library::Referenced),
    r#"import { send, work, type Transaction } from "zirbana/jobs";
import type { EventsMessage, EventsMessageMoved, ReceiptsMessage, ReceiptsMessageState } from "./messages.ts";
import { getEvents, getInbox, getReceipts } from "./orders.ts";

declare const transaction: Transaction;
const receipt: ReceiptsMessage = { id: 7, lines: [{ name: "pen" }], state: "open" };
await send(transaction, getReceipts(), receipt);
await send(transaction, getReceipts(), { ...receipt, id: 9007199254740993n, amounts: [2.5], ledger: 9007199254740993n });
await work(getInbox(), (job) => {
    const identifier = BigInt(job.payload.id);
    const first: string | undefined = job.payload.lines[0]?.name;
    if (first === undefined || identifier < 0n) return { failed: {} };
});
const paid: ReceiptsMessageState = "paid";
const moved: EventsMessageMoved = { type: "moved", "read-at": 1.5, root: { label: "a", next: { label: "b" }, children: [] }, visits: 3 };
await send(transaction, getEvents(), moved);
export const label = (event: EventsMessage): string | undefined => typeof event === "object" ? event.root?.next?.children?.[0]?.label ?? event.type : paid;
// @ts-expect-error
await send(transaction, getEvents(), { type: "moved", root: { label: "a", next: { label: 1 } } });
// @ts-expect-error
await send(transaction, getReceipts(), { id: "7", lines: [], state: "open" });
// @ts-expect-error
await work(getInbox(), (job) => void job.payload.total);
"#
)]
#[case::javascript(
    (Language::JavaScript, Library::Referenced),
    r#"import { getInbox } from "./orders.ts";

/** @import { EventsMessage, EventsMessageMoved, ReceiptsMessage } from "./messages.ts" */
/** @import { Receiver } from "zirbana/connections" */

/** @type {ReceiptsMessage} */
export const receipt = { id: 7, lines: [{ name: "pen" }], state: "open" };
/** @type {EventsMessageMoved} */
export const moved = { type: "moved", "read-at": 1.5, root: { label: "a", next: { label: "b" }, children: [] }, visits: 3 };
/** @param {EventsMessage} event */
export const label = (event) => typeof event === "object" ? event.root?.next?.label : "one";
/** @type {Receiver<ReceiptsMessage>} */
export const inbox = getInbox();
// @ts-expect-error
/** @type {ReceiptsMessage} */ export const refused = { id: 7, lines: [], state: "lost" };
// @ts-expect-error
/** @type {Receiver<string>} */ export const other = getInbox();
"#
)]
#[case::python(
    (Language::Python, Library::Referenced),
    r#"from json import dumps
from typing import Literal
from orders import get_inbox, get_origin, get_receipts, resources
from orders.messages import EventsMessageMoved, ReceiptsMessage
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
    label: str = moved["root"]["next"]["label"]
    moved["root"]["next"]["name"]  # ty: ignore[invalid-typed-dict-key]
    await work(get_inbox(), handle)


properties = ("STORE", "URL", "POOL_URL", "NAME", "APP", "TLS")
values = {f"ZIRBANA_{key}_{name}": "false" if name == "TLS" else f"ZIRBANA_{key}_{name}" for key in ("EVENTS", "INBOX", "ORIGIN", "RECEIPTS") for name in properties}
found = resources(values)
assert (found.inbox, found.origin, found.receipts) == (get_inbox(values), get_origin(values), get_receipts(values))
assert found.inbox.message is not None and found.inbox.message["required"] == ["id", "lines", "state"]
outgoing: ReceiptsMessage = {
    "id": 9007199254740993, "state": "open",
    "lines": [{"name": found.inbox.name, "None": found.inbox.tls}, {"name": found.origin.name}, {"name": found.receipts.name}],
}
moved: EventsMessageMoved = {"type": "moved", "read-at": 1.5, "root": {"label": "a", "next": {"label": "b"}, "children": []}}
print(dumps([outgoing, {**moved, "visits": 3}]))
"#
)]
#[case::csharp(
    (Language::CSharp, Library::Referenced),
    r#"using System.Text.Json;
using Zirbana;
using Zirbana.OrdersApp;

ResourceValues found = Resources.Load(static name => name.EndsWith("_TLS", StringComparison.Ordinal) ? "false" : name);
QueueReceiverConnection<ReceiptsMessage> inbox = found.Inbox;
QueueConnection<string?> origin = found.Origin;
ReceiptsMessage receipt = new()
{
    Id = 9007199254740993, State = ReceiptsMessageState.Open,
    Lines = [new() { Name = inbox.Name, None = inbox.Connection.Tls }, new() { Name = origin.Name }, new() { Name = found.Receipts.Name }],
};
EventsMessageMoved moved = new()
{
    ReadAt = 1.5, Root = new() { Label = "a", Next = new() { Label = "b" }, Children = [] },
    Others = new Dictionary<string, long> { ["visits"] = 3 },
};
Console.Write($"[{JsonSerializer.Serialize(receipt, MessagesJson.Default.ReceiptsMessage)}, {JsonSerializer.Serialize(moved)}]");
"#
)]
#[case::rust((Language::Rust, Library::Embedded), RUST)]
#[case::rust_with_a_shared_library((Language::Rust, Library::Referenced), RUST)]
fn a_message_type_reaches_the_code_that_sends_and_the_code_that_receives(#[case] (language, library): (Language, Library), #[case] consumer: &str) -> Result<(), Failure> {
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
    let node = json!({
        "type": "object",
        "properties": { "label": { "type": "string" }, "next": { "$ref": "#/$defs/Node" }, "children": { "type": "array", "items": { "$ref": "#/$defs/Node" } } },
        "required": ["label"],
        "additionalProperties": false
    });
    let moved = json!({
        "type": "object",
        "properties": { "type": { "const": "moved" }, "read-at": { "type": "number" }, "to string": { "type": "boolean" }, "root": { "$ref": "#/$defs/Node" } },
        "required": ["type"],
        "additionalProperties": { "type": "integer" }
    });
    let event = json!({ "$defs": { "Node": node }, "anyOf": [{ "const": 1 }, moved] });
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
    write_apps(project.path(), (language, library), &[orders])?;
    let program = project.path().join("consumer").with_extension(extension(language));
    fs_err::write(&program, consumer)?;
    let printed = match language {
        Language::Python => {
            run_command(&mut type_checker(project.path()))?;
            run_command(Command::new("python3").arg("-B").arg(program).env("PYTHONPATH", root.join(PYTHON_PACKAGES)))?
        }
        Language::CSharp => {
            let file = project.path().join("Orders.csproj");
            write_csproj(&file, "Exe", SHARED_CSHARP)?;
            run_command(&mut build_dotnet(&file)?)?
        }
        Language::Rust => {
            let shared = if library == Library::Embedded { String::new() } else { format!("zirbana-resources.path = {:?}\n", root.join("crates/definition/resources")) };
            let dependencies = format!("[dependencies]\nserde = {{ version = \"1\", features = [\"derive\"] }}\nserde_json = \"1\"\n{shared}");
            let manifest = format!("[workspace]\n\n[package]\nname = \"orders\"\nedition = \"2024\"\n\n[[bin]]\nname = \"orders\"\npath = \"consumer.rs\"\n\n{dependencies}");
            fs_err::write(project.path().join("Cargo.toml"), manifest)?;
            fs_err::copy(root.join("Cargo.lock"), project.path().join("Cargo.lock"))?;
            run_command(Command::new("cargo").args(["run", "--quiet", "--offline"]).current_dir(project.path()))?
        }
        Language::TypeScript | Language::JavaScript => {
            let options =
                json!({ "allowJs": true, "checkJs": true, "types": ["node"], "typeRoots": [root.join("node_modules/@types")], "paths": { "zirbana/*": [root.join("sdks/typescript/zirbana/*.ts")] } });
            fs_err::write(project.path().join("tsconfig.json"), json!({ "extends": root.join("tests/fixtures/tsconfig.json"), "compilerOptions": options }).to_string())?;
            fs_err::write(project.path().join("package.json"), r#"{ "type": "module" }"#)?;
            return run_command(Command::new(root.join("node_modules/.bin/tsc")).arg("-p").arg(project.path())).map(drop);
        }
    };
    let expected = json!([
        {
            "id": 9_007_199_254_740_993_i64, "state": "open",
            "lines": [{"name": "ZIRBANA_INBOX_NAME", "None": false}, {"name": "ZIRBANA_ORIGIN_NAME"}, {"name": "ZIRBANA_RECEIPTS_NAME"}]
        },
        { "type": "moved", "read-at": 1.5, "root": { "label": "a", "next": { "label": "b" }, "children": [] }, "visits": 3 }
    ]);
    assert_eq!(zirbana::decoding::read::<Value>(printed.as_bytes())?, expected);
    Ok(())
}

#[test]
fn a_script_of_a_site_gets_its_types_from_the_file_beside_its_reader() -> Result<(), Failure> {
    const SCRIPT: &str = r#"import { getDb, loadResources } from "./guide.js";

/** @type {Promise<{ readonly title: string }>} */
export const site = loadResources();
/** @type {string | null} */
export const authority = getDb({}).authority;
// @ts-expect-error
/** @type {string} */ export const leaked = getDb({}).password;
"#;
    let project = TempDir::new()?;
    let guide = reading::app_definitions()?.into_iter().filter(|app| app.id.name().as_ref() == "guide").collect::<Vec<_>>();
    write_apps(project.path(), (Language::JavaScript, Library::Embedded), &guide)?;
    let config = json!({ "compilerOptions": { "checkJs": true, "module": "nodenext", "strict": true, "types": [] } });
    write_files(project.path(), vec![("main.js".into(), SCRIPT.to_owned()), ("jsconfig.json".into(), config.to_string()), ("package.json".into(), json!({ "type": "module" }).to_string())])?;
    run_command(Command::new(Path::new(ROOT).join("node_modules/.bin/tsc")).arg("-p").arg(project.path().join("jsconfig.json"))).map(drop)
}

#[test]
fn csharp_connection_strings_keep_each_address_and_the_options_of_its_url() -> Result<(), Failure> {
    const PROGRAM: &str = r#"
using System.Data.Common;
using System.Text.Json;
using Zirbana;

RelationalDatabaseConnection remote = new("", 1, "", "", "",
    "postgresql://portfolio%40owner:hush%3Adb%3Bpart@primary.example.test:5544/portfolio%2Ddb?options=-c%20search_path%3Dbilling&sslrootcert=system",
    "", "postgresql://readonly:hush%40read@replica.example.test:5546/portfolio%2Ddb?sslmode=verify-ca&application_name=reports+jobs%3D%22night%22&channel_binding=require&unknown=1", true, null);
QueueReceiverConnection local = new("postgres", "", "postgresql://local:@[::1]/portfolio", "uploads", false);
QueueReceiverConnection several = new("postgres", "", "postgresql://one.example.test:5432,two.example.test:5433/shop?user=app&password=hush%26more&target_session_attrs=read-write", "uploads", true);
string[] stated = [(string)remote.ConnectionString, (string)remote.ReadConnectionString, (string)local.PoolConnectionString, (string)several.PoolConnectionString];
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
        { "host": "replica.example.test", "port": "5546", "username": "readonly", "password": "hush@read", "database": "portfolio-db", "ssl mode": "verifyca",
          "application name": "reports+jobs=\"night\"", "channel binding": "require" },
        { "host": "::1", "username": "local", "database": "portfolio", "ssl mode": "Disable", "no reset on close": "True" },
        { "host": "one.example.test:5432,two.example.test:5433", "username": "app", "password": "hush&more", "database": "shop", "ssl mode": "VerifyFull",
          "target session attributes": "read-write", "no reset on close": "True" }
    ]);
    assert_eq!(zirbana::decoding::read::<Value>(printed.as_bytes())?, want);
    Ok(())
}
