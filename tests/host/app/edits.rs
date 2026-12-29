use core::error::Error;
use core::net::SocketAddr;
use core::time::Duration;
use std::collections::BTreeSet;
use std::process::Command;

use bollard::query_parameters::ListImagesOptions;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};
use zirbana_deployment::host::ownership::NAMESPACE;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::{Phase, Session};
use zirbana_docker_tests::Object;

use crate::support::checkout::{Checkout, address, serving};
use crate::support::endpoint::local_docker;
use crate::support::{own, session_on};

// --- [VALUES] --------------------------------------------------------------------------

const PROCESS: &str = "app:web/process:serve";

const LOCKFILE: &str = include_str!("../../crates/containers/build/host/fixtures/lone/pnpm-lock.yaml");

const MANIFEST: &str = r#"{ "packageManager": "pnpm@13.0.0-alpha.0", "type": "module" }"#;

const SERVER: &str = "import { createServer } from 'node:http';
import { page } from './page.js';
const server = createServer((_, answer) => answer.end(page)).listen(Number(process.env.PORT));
process.once('SIGTERM', () => server.close());
";

const BUILD: &str = "import { randomUUID } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import { title } from './title.js';
writeFileSync('page.js', `export const page = '${title} ${randomUUID()}';`);
";

const CRATE: &str = r#"[package]
name = "web"
version = "0.1.0"
edition = "2024"

[[bin]]
name = "web"
path = "main.rs"
"#;

const CARGO_LOCK: &str = r#"version = 4

[[package]]
name = "web"
version = "0.1.0"
"#;

const MAIN: &str = r#"mod title;

use std::io::{BufRead, BufReader, Result, Write};
use std::net::{TcpListener, TcpStream};

fn answer(mut client: TcpStream) -> Result<()> {
    let mut lines = BufReader::new(client.try_clone()?).lines();
    while lines.next().transpose()?.is_some_and(|line| !line.is_empty()) {}
    write!(client, "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", title::TITLE.len(), title::TITLE)
}

fn main() -> Result<()> {
    let port = std::env::var("PORT").map_err(std::io::Error::other)?;
    TcpListener::bind(format!("0.0.0.0:{port}"))?.incoming().flatten().for_each(|client| drop(answer(client)));
    Ok(())
}
"#;

const PROJECT: &str = r#"<Project Sdk="Microsoft.NET.Sdk.Web">
  <PropertyGroup>
    <TargetFramework>net10.0</TargetFramework>
    <ImplicitUsings>enable</ImplicitUsings>
  </PropertyGroup>
</Project>
"#;

const PROGRAM: &str = r#"var app = WebApplication.CreateBuilder(args).Build();
app.MapGet("/", () => Page.Title);
app.Run($"http://+:{Environment.GetEnvironmentVariable("PORT")}");
"#;

const WITHIN: Duration = Duration::from_secs(60);

// --- [FIXTURES] ------------------------------------------------------------------------

fn develop(trial: &Checkout, source: &Value, files: &[(&str, &str)], process: &Value) -> Result<(), Box<dyn Error>> {
    own(&trial.docker, &[Object::Image(&format!("{NAMESPACE}/{}/*", trial.project))])?;
    fs_err::create_dir(trial.root.path().join("web"))?;
    files.iter().try_for_each(|(name, text)| write(trial, name, text))?;
    Command::new("git").args(["init", "--quiet"]).arg(trial.root.path()).status()?.exit_ok()?;
    let mut serve = json!({ "port": 8080, "keep": { "ready": { "http": "/" }, "stop": { "within": "2s" } } });
    serve.as_object_mut().into_iter().for_each(|fields| fields.extend(process.as_object().cloned().unwrap_or_default()));
    Ok(trial.define(&json!({ "apps": [{ "id": "app:web", "source": source, "processes": { "serve": serve } }] }))?)
}

fn write(trial: &Checkout, name: &str, text: &str) -> std::io::Result<()> {
    let file = trial.root.path().join("web").join(name);
    file.parent().map_or(Ok(()), fs_err::create_dir_all)?;
    fs_err::write(file, text)
}

fn container(session: &Session) -> Result<&str, Box<dyn Error>> { Ok(serving(session, PROCESS)?.container.as_deref().ok_or("the session names no container")?) }

fn refusal(session: &Session) -> Option<&str> {
    let artifacts = session.components.iter().find(|(address, _)| address.to_string() == "app:web/artifacts")?.1;
    if let Some(Phase::Failed { failure }) = &artifacts.update { Some(&failure.message) } else { None }
}

async fn images(trial: &Checkout) -> Result<BTreeSet<String>, bollard::errors::Error> {
    let filters = [("reference".to_owned(), vec![format!("{NAMESPACE}/{}/*", trial.project)])].into();
    let listed = trial.docker.api().list_images(Some(ListImagesOptions { filters: Some(filters), ..ListImagesOptions::default() })).await?;
    Ok(listed.into_iter().map(|image| image.id).collect())
}

async fn page(address: SocketAddr) -> reqwest::Result<String> {
    let client = reqwest::Client::builder().pool_max_idle_per_host(0).build()?;
    client.get(format!("http://{address}/")).send().await?.error_for_status()?.text().await
}

async fn pages(address: SocketAddr, last: &str) -> Result<BTreeSet<String>, Box<dyn Error>> {
    let asking = async {
        let mut pages = BTreeSet::new();
        while !pages.contains(last) {
            pages.insert(page(address).await?);
        }
        Ok::<_, reqwest::Error>(pages)
    };
    Ok(timeout(WITHIN, asking).await??)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_edited_source_takes_over_without_an_image_or_a_refused_request_and_an_edited_lockfile_builds_one() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "successor")?;
    let files = [("package.json", MANIFEST), ("pnpm-lock.yaml", LOCKFILE), ("server.js", SERVER), ("page.js", "export const page = 'first';")];
    develop(&trial, &json!({ "node": { "path": "web" } }), &files, &json!({ "entry": ["node", "server.js"] }))?;
    let mut up = trial.up().await?;
    let (first, built) = (container(&up.session)?.to_owned(), images(&trial).await?);

    let (answered, written) = tokio::join!(pages(up.address, "second"), async { write(&trial, "page.js", "export const page = 'second';") });
    written?;
    assert_eq!(answered?, BTreeSet::from(["first", "second"].map(str::to_owned)), "answers while the versions change");
    let edited = up.reports.until(|session| session.settled && container(session).is_ok_and(|current| current != first)).await?;
    assert_eq!((address(&edited)?, &images(&trial).await?), (up.address, &built), "the address and images after the edit");

    let second = container(&edited)?;
    write(&trial, "pnpm-lock.yaml", &format!("{LOCKFILE}\n"))?;
    up.reports.until(|session| session.settled && container(session).is_ok_and(|current| current != second)).await?;
    assert_ne!(images(&trial).await?.difference(&built).count(), 0, "images the lockfile added");
    assert_eq!(page(up.address).await?, "second");
    up.interrupted().await
}

#[rstest]
#[case::node(
    json!({ "node": { "path": "web" } }),
    json!({ "entry": ["node", "server.js"], "develop": ["node", "--watch", "server.js"] }),
    &[("package.json", MANIFEST), ("pnpm-lock.yaml", LOCKFILE), ("server.js", SERVER)],
    ("page.js", "export const page = ", ";")
)]
#[case::an_installed_python_package(
    json!({ "python": { "path": "web" } }),
    json!({ "entry": ["uvicorn", "pages.server:app", "--host", "0.0.0.0", "--port", "8080"], "develop": ["uvicorn", "pages.server:app", "--reload", "--host", "0.0.0.0", "--port", "8080"] }),
    &[
        ("pyproject.toml", include_str!("../fixtures/uvicorn/pyproject.toml")),
        ("uv.lock", include_str!("../fixtures/uvicorn/uv.lock")),
        ("pages/__init__.py", ""),
        ("pages/server.py", include_str!("../fixtures/uvicorn/pages/server.py")),
    ],
    ("pages/page.py", "page = ", "")
)]
#[tokio::test]
async fn a_development_server_gets_each_edit_in_the_container_that_runs(
    #[case] source: Value,
    #[case] process: Value,
    #[case] files: &[(&str, &str)],
    #[case] (name, before, after): (&str, &str, &str),
) -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "reload")?;
    let titled = |title: &str| format!("{before}\"{title}\"{after}\n");
    develop(&trial, &source, &[files, &[(name, titled("first").as_str())]].concat(), &process)?;
    let mut up = trial.up().await?;
    let (first, mut revision) = (container(&up.session)?.to_owned(), up.session.revision.clone());

    for text in ["second", "third"] {
        write(&trial, name, &titled(text))?;
        let edited = up.reports.until(|session| session.settled && session.revision != revision).await?;
        let reloading = async {
            while !page(up.address).await.is_ok_and(|page| page == text) {
                sleep(Duration::from_millis(50)).await;
            }
        };
        timeout(WITHIN, reloading).await.map_err(|_| format!("the development server never answered `{text}`"))?;
        assert_eq!(container(&edited)?, first, "after `{text}`");
        revision = edited.revision;
    }
    up.interrupted().await
}

#[rstest]
#[case::node(
    json!({ "node": { "path": "web", "build": ["node", "build.js"] } }),
    json!({ "entry": ["node", "server.js"] }),
    &[("package.json", MANIFEST), ("pnpm-lock.yaml", LOCKFILE), ("server.js", SERVER), ("build.js", BUILD)],
    ("title.js", "export const title = ", ";"),
    "SyntaxError"
)]
#[case::rust(
    json!({ "rust": { "path": "web", "bin": "web" } }),
    json!({}),
    &[("Cargo.toml", CRATE), ("Cargo.lock", CARGO_LOCK), ("main.rs", MAIN)],
    ("title.rs", "pub const TITLE: &str = ", ";"),
    "expected expression"
)]
#[case::dotnet(
    json!({ "dotnet": { "path": "web/Web.csproj" } }),
    json!({}),
    &[("Web.csproj", PROJECT), ("Program.cs", PROGRAM)],
    ("Page.cs", "static class Page { public static string Title => ", "; }"),
    "CS1525"
)]
#[tokio::test]
async fn an_edit_compiles_without_an_image_and_one_that_does_not_compile_leaves_the_last_version_serving(
    #[case] source: Value,
    #[case] process: Value,
    #[case] files: &[(&str, &str)],
    #[case] (name, before, after): (&str, &str, &str),
    #[case] printed: &str,
) -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "compile")?;
    let titled = |title: &str| format!("{before}{title}{after}\n");
    let first = titled("\"first\"");
    develop(&trial, &source, &[files, &[(name, first.as_str())]].concat(), &process)?;
    let mut up = trial.up().await?;
    let (former, built) = (container(&up.session)?.to_owned(), images(&trial).await?);

    write(&trial, name, &titled("\"second\""))?;
    let edited = up.reports.until(|session| session.settled && container(session).is_ok_and(|current| current != former)).await?;
    let answered = page(up.address).await?;
    assert_eq!((answered.split(' ').next(), images(&trial).await?), (Some("second"), built), "the page and images after the edit");

    write(&trial, name, &titled(""))?;
    let refused = up.reports.until(|session| session.settled && refusal(session).is_some()).await?;
    let compiler = refusal(&refused).ok_or("the session reports no failure")?;
    assert!(compiler.contains(printed), "what the compiler printed: {compiler}");
    assert_eq!((page(up.address).await?, container(&refused)?), (answered, container(&edited)?), "the version that compiled");
    up.interrupted().await
}

#[tokio::test]
async fn a_version_compiles_once_for_the_sessions_that_follow_each_other() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "once")?;
    let files = [("package.json", MANIFEST), ("pnpm-lock.yaml", LOCKFILE), ("server.js", SERVER), ("build.js", BUILD), ("title.js", "export const title = 'first';")];
    develop(&trial, &json!({ "node": { "path": "web", "build": ["node", "build.js"] } }), &files, &json!({ "entry": ["node", "server.js"] }))?;
    let mut server = session_on(trial.home.path(), &docker, false).await?;
    let up = trial.up().await?;
    let compiled = page(up.address).await?;
    up.interrupted().await?;
    timeout(WITHIN, server.wait()).await??.exit_ok()?;
    let archives = EngineHome::User(trial.home.path()).path(Location::Revisions { project: &trial.project.name });
    assert_eq!(fs_err::read_dir(archives)?.count(), 0, "archives after the session");

    let again = trial.up().await?;
    assert_eq!(page(again.address).await?, compiled);
    again.interrupted().await
}
