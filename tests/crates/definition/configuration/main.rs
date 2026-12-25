#![feature(default_field_values)]

mod crates;
mod placement;
#[cfg(feature = "postgres")]
mod queries;
mod reading;
mod records;

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::app::App;
use zirbana_configuration::{ProjectError, Target};

// --- [VALUES] --------------------------------------------------------------------------

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
const DOTNET_FRAMEWORK: &str = "net11.0";
const SHARED_CSHARP: &str = concat!(
    r#"<ItemGroup><Compile Include=""#,
    env!("CARGO_MANIFEST_DIR"),
    r#"/csharp/Reading.cs" /><Compile Include=""#,
    env!("CARGO_MANIFEST_DIR"),
    r#"/../../../sdks/dotnet/Zirbana/Connections.g.cs" /></ItemGroup>"#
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn passed(command: &mut Command) -> Result<String, Failure> {
    let output = command.output()?;
    let printed = [output.stdout, output.stderr].map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).concat();
    if output.status.success() { Ok(printed) } else { Err(Failure::Ended { program: command.get_program().into(), status: output.status, printed }) }
}

const fn extension(target: &Target) -> &'static str {
    match target {
        Target::TypeScript => "ts",
        Target::JavaScript => "js",
        Target::Python => "py",
        Target::Rust { .. } => "rs",
        Target::CSharp { .. } => "cs",
    }
}

fn write_apps(folder: &Path, target: &Target, apps: &[App]) -> io::Result<()> {
    apps.iter().try_for_each(|app| {
        let name = app.id.name().to_string();
        let target = match target {
            Target::CSharp { library, .. } => Target::CSharp { namespace: format!("3d.my-api.event.{name}"), library: *library },
            target => target.clone(),
        };
        fs_err::write(folder.join(name).with_extension(extension(&target)), target.render(app))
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

fn dotnet(project: &Path) -> Result<Command, Failure> {
    let folder = project.with_file_name("");
    let mut build = Command::new("dotnet");
    build.args(["build", "--disable-build-servers", "--nologo", "-warnaserror"]).arg(project);
    let environment = [("DOTNET_CLI_HOME", folder.clone()), ("NUGET_PACKAGES", folder.join(".nuget/packages")), ("NUGET_HTTP_CACHE_PATH", folder.join(".nuget/http"))];
    passed(build.envs(environment).env("DOTNET_NOLOGO", "1").env("DOTNET_CLI_TELEMETRY_OPTOUT", "1"))?;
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
    let apps = reading::apps()?.into_iter().filter(|app| ["server", "guide"].contains(&app.id.name().as_ref())).collect::<Vec<_>>();
    write_apps(project.path(), &target, &apps)?;
    fs_err::write(project.path().join("consumer").with_extension(extension(&target)), consumer)?;
    let root = Path::new(ROOT);
    if target == Target::Python {
        return passed(Command::new("ty").args(["check", "--project", ROOT, "--extra-search-path"]).arg(project.path()).arg(project.path())).map(drop);
    }
    let config = json!({ "extends": root.join("tests/fixtures/tsconfig.json"), "compilerOptions": { "isolatedDeclarations": true, "declaration": true } });
    fs_err::write(project.path().join("tsconfig.json"), config.to_string())?;
    fs_err::write(project.path().join("package.json"), r#"{ "type": "module" }"#)?;
    passed(Command::new(root.join("node_modules/.bin/tsc")).arg("-p").arg(project.path())).map(drop)
}

#[test]
fn csharp_connection_strings_keep_each_address_and_the_options_of_its_url() -> Result<(), Failure> {
    const PROGRAM: &str = r#"
using System.Data.Common;
using System.Text.Json;
using Zirbana;

RelationalDatabaseConnection remote = new("", 1, "", "", "",
    "postgresql://portfolio%40owner:hush%3Adb%3Bpart@primary.example.test:5544/portfolio%2Ddb?options=-c%20search_path%3Dbilling",
    "postgresql://pool%2Bclient@pool.example.test:6445/portfolio%2Ddb",
    "postgresql://readonly:hush%40read@replica.example.test:5546/portfolio%2Ddb?sslmode=verify-ca&application_name=reports+jobs%3D%22night%22&channel_binding=require&unknown=1", true);
QueueReceiverConnection local = new("postgres", "postgresql://local:@127.0.0.1/portfolio", "postgresql://local@[::1]:6432/portfolio", "uploads", false);
string[] stated = [remote.ConnectionString, remote.PoolConnectionString, remote.ReadConnectionString, local.ConnectionString, local.PoolConnectionString];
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
    let printed = passed(&mut dotnet(&project)?)?;
    let want = json!([
        { "host": "primary.example.test", "port": "5544", "username": "portfolio@owner", "password": "hush:db;part", "database": "portfolio-db", "ssl mode": "VerifyFull",
          "options": "-c search_path=billing" },
        { "host": "pool.example.test", "port": "6445", "username": "pool+client", "database": "portfolio-db", "ssl mode": "VerifyFull", "no reset on close": "True" },
        { "host": "replica.example.test", "port": "5546", "username": "readonly", "password": "hush@read", "database": "portfolio-db", "ssl mode": "VerifyCA",
          "application name": "reports+jobs=\"night\"", "channel binding": "require" },
        { "host": "127.0.0.1", "username": "local", "database": "portfolio", "ssl mode": "Disable" },
        { "host": "::1", "port": "6432", "username": "local", "database": "portfolio", "ssl mode": "Disable", "no reset on close": "True" }
    ]);
    assert_eq!(zirbana::decoding::read::<Value>(printed.as_bytes())?, want);
    Ok(())
}
