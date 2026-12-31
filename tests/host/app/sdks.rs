use core::time::Duration;
use std::path::Path;
use std::process::Stdio;

use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::process::Command;
use tokio::time::timeout;
use zirbana::decoding::read;
use zirbana_accounts_tests::Outcome;
use zirbana_configuration::{Inputs, Language, Library, Reader};
use zirbana_declarations::{Backend, app, backend, image, postgres, queue, receive};

use crate::support::checkout::module;
use crate::support::endpoint::docker_host;
use crate::support::fixtures::home_of_run;
use crate::support::programs::{idle, site};
use crate::support::{BUSYBOX, ENGINE, link_sdk, succeeded, unique};

// --- [VALUES] --------------------------------------------------------------------------

const PROJECT: &str = concat!(
    r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup>
        <OutputType>Exe</OutputType><TargetFramework>net11.0</TargetFramework><ImplicitUsings>enable</ImplicitUsings><Nullable>enable</Nullable>
    </PropertyGroup><ItemGroup><PackageReference Include="Npgsql" Version="11.0.0" /><ProjectReference Include=""#,
    env!("CARGO_MANIFEST_DIR"),
    r#"/../sdks/dotnet/Zirbana.Engine/Zirbana.Engine.csproj" /><Compile Include=""#,
    env!("CARGO_MANIFEST_DIR"),
    r#"/../tests/host/fixtures/Visit.cs" /></ItemGroup></Project>"#
);

// --- [FIXTURES] ------------------------------------------------------------------------

fn exchanging() -> Backend {
    let signed = queue("signed");
    let shop = site("shop", "amber").resources("db", postgres()).resources("signed", &signed).processes("order-worker", idle());
    let archive = app("archive", image(BUSYBOX)).resources("db", postgres()).resources("signed", receive(&signed)).processes("worker", idle());
    backend(unique("sdks")).apps([shop, archive])
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::typescript(Language::TypeScript, "ts", &["node", concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/host/fixtures/visit.ts")])]
#[case::python(Language::Python, "py", &[concat!(env!("CARGO_MANIFEST_DIR"), "/../.venv/bin/python"), concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/host/fixtures/visit.py")])]
#[case::csharp(Language::CSharp, "g.cs", &["dotnet", "bin/Debug/net11.0/Visit.dll"])]
#[tokio::test]
async fn a_test_visits_an_app_whose_processes_end_and_works_both_sides_of_a_queue(#[case] language: Language, #[case] extension: &str, #[case] command: &[&str]) -> Outcome {
    let folder = TempDir::new()?;
    link_sdk(folder.path())?;
    let root = &folder.path().join("project");
    fs_err::create_dir(root)?;
    let exchanging = exchanging();
    fs_err::write(root.join("backend.ts"), module(&exchanging.document()?))?;
    let document = zirbana_project_tests::document(&exchanging)?;
    for app in &document.apps {
        let reader = Reader { path: format!("{}.{extension}", app.id.name()).into(), language, library: Library::Referenced, .. };
        let files = reader.render(&document, app, Inputs { .. }).map_err(|refusals| format!("{refusals:?}"))?;
        files.into_iter().try_for_each(|(path, text)| fs_err::write(root.join(path), text))?;
    }
    if language == Language::CSharp {
        fs_err::write(root.join("Visit.csproj"), PROJECT)?;
        Command::new("dotnet").args(["build", "--nologo", "--disable-build-servers"]).current_dir(root).status().await?.exit_ok()?;
    }
    let (program, arguments) = command.split_first().ok_or("a program")?;
    let modules = format!("{}:{}", Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/python/zirbana/python")).display(), root.display());
    let mut visiting = Command::new(program);
    visiting.args(arguments).arg(ENGINE).current_dir(root).env("HOME", home_of_run()?).env("DOCKER_HOST", docker_host()?).env("PYTHONPATH", modules);
    let visited = succeeded(timeout(Duration::from_mins(3), visiting.stdin(Stdio::null()).kill_on_drop(true).output()).await??)?;

    assert_eq!(read::<Value>(visited.as_bytes())?, json!({ "pages": ["amber", "amber"], "isDown": true, "jobs": [["indigo"], ["indigo"]] }));
    Ok(())
}
