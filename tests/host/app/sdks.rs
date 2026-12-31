use core::time::Duration;
use std::process::Stdio;

use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::process::Command;
use zirbana_accounts_tests::Outcome;
use zirbana_configuration::{Inputs, Language, Library, Reader};
use zirbana_declarations::{app, backend, image, postgres, queue, receive};

use crate::support::checkout::module;
use crate::support::endpoint::docker_host;
use crate::support::examples::ROOT;
use crate::support::fixtures::home_of_run;
use crate::support::programs::{idle, site};
use crate::support::{BUSYBOX, ENGINE, Invocation, link_sdk, succeeded, unique};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::typescript(Language::TypeScript, "ts", r#"HOME="$2" exec node "$0/tests/host/fixtures/visit.ts" "$1""#)]
#[case::python(Language::Python, "py", r#"HOME="$2" PYTHONPATH="$0/sdks/python/zirbana/python:$PWD" exec "$0/.venv/bin/python" "$0/tests/host/fixtures/visit.py" "$1""#)]
#[case::csharp(Language::CSharp, "g.cs", r#"dotnet build --nologo --disable-build-servers >&2 && HOME="$2" exec dotnet bin/Debug/net11.0/Visit.dll "$1""#)]
#[tokio::test]
async fn a_test_visits_an_app_whose_processes_end_and_works_both_sides_of_a_queue_with_rows_of_its_own(#[case] language: Language, #[case] extension: &str, #[case] program: &str) -> Outcome {
    let (folder, signed) = (TempDir::new()?, queue("signed"));
    link_sdk(folder.path())?;
    let root = &folder.path().join("project");
    fs_err::create_dir(root)?;
    let shop = site("shop", "amber").resources("db", postgres()).resources("signed", &signed).processes("order-worker", idle());
    let archive = app("archive", image(BUSYBOX)).resources("db", postgres()).resources("signed", receive(&signed)).processes("worker", idle());
    let exchanging = backend(unique("sdks")).apps([shop, archive]);
    let project = format!(
        r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup>
            <OutputType>Exe</OutputType><TargetFramework>net11.0</TargetFramework><ImplicitUsings>enable</ImplicitUsings><Nullable>enable</Nullable>
        </PropertyGroup><ItemGroup>
            <PackageReference Include="Npgsql" Version="11.0.0" /><ProjectReference Include="{ROOT}/sdks/dotnet/Zirbana.Engine/Zirbana.Engine.csproj" />
            <Compile Include="{ROOT}/tests/host/fixtures/Visit.cs" />
        </ItemGroup></Project>"#
    );
    [("backend.ts", module(&exchanging.document()?)), ("Visit.csproj", project)].into_iter().try_for_each(|(file, text)| fs_err::write(root.join(file), text))?;
    let document = zirbana_project_tests::document(&exchanging)?;
    for app in &document.apps {
        let reader = Reader { path: format!("{}.{extension}", app.id.name()).into(), language, library: Library::Referenced, .. };
        let files = reader.render(&document, app, Inputs { .. }).map_err(|refusals| format!("{refusals:?}"))?;
        files.into_iter().try_for_each(|(path, text)| fs_err::write(root.join(path), text))?;
    }
    let mut visiting = Command::new("sh");
    visiting.args(["-c", program, ROOT, ENGINE]).arg(home_of_run()?).current_dir(root).env("DOCKER_HOST", docker_host()?);
    visiting.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let visited = succeeded(visiting.within(Duration::from_mins(5)).await?)?;
    let delivered = json!({ "payloads": ["indigo"], "posted": 2 });
    assert_eq!(zirbana::decoding::read::<Value>(visited.as_bytes())?, json!({ "pages": ["amber", "amber"], "isDown": true, "jobs": [delivered, delivered] }));
    Ok(())
}
