use core::time::Duration;
use std::process::Stdio;

use rstest::rstest;
use serde_json::{Value, json};
use tokio::process::Command;
use zirbana_accounts_tests::Outcome;
use zirbana_configuration::{Inputs, Language, Library, Reader, SourceTree};
use zirbana_declarations::{app, image, postgres, queue, receive};

use super::examples::ROOT;
use crate::support::checkout::Checkout;
use crate::support::programs::{idle, site};
use crate::support::{BUSYBOX, ENGINE, Invocation, succeeded};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::typescript(Language::TypeScript, "ts", r#"HOME="$2" exec node "$0/tests/host/fixtures/visit.ts" "$1""#)]
#[case::python(Language::Python, "py", r#"HOME="$2" PYTHONPATH="$0/sdks/python/zirbana/python:$PWD" exec "$0/.venv/bin/python" "$0/tests/host/fixtures/visit.py" "$1""#)]
#[case::csharp(Language::CSharp, "g.cs", r#"dotnet build --nologo --disable-build-servers >&2 && HOME="$2" exec dotnet bin/Debug/net12.0/Visit.dll "$1""#)]
#[tokio::test]
async fn a_test_visits_an_app_whose_processes_end_and_works_both_sides_of_a_queue_with_rows_of_its_own(#[case] language: Language, #[case] extension: &str, #[case] program: &str) -> Outcome {
    let (trial, signed) = (Checkout::new("sdks").await?, queue("signed"));
    let shop = site("shop", "amber").resources("db", postgres()).resources("signed", &signed).processes("order-worker", idle());
    let archive = app("archive", image(BUSYBOX)).resources("db", postgres()).resources("signed", receive(&signed)).processes("worker", idle());
    let exchanging = trial.backend().apps([shop, archive]);
    let project = format!(
        r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup>
            <OutputType>Exe</OutputType><TargetFramework>net12.0</TargetFramework><ImplicitUsings>enable</ImplicitUsings><Nullable>enable</Nullable>
        </PropertyGroup><ItemGroup>
            <PackageReference Include="Npgsql" Version="11.0.0" /><ProjectReference Include="{ROOT}/sdks/dotnet/Zirbana.Engine/Zirbana.Engine.csproj" />
            <Compile Include="{ROOT}/tests/host/fixtures/Visit.cs" />
        </ItemGroup></Project>"#
    );
    trial.declare(&exchanging)?;
    trial.write("Visit.csproj", &project)?;
    let (root, document) = (trial.root.path(), zirbana_project_tests::document(&exchanging)?);
    let readers = document.apps.iter().map(|app| (app, Ok(Reader { path: format!("{}.{extension}", app.id.name()).into(), language, library: Library::Referenced, .. })));
    let files = SourceTree { root, document: &document, .. }.render(readers, Inputs { .. }).await?;
    files.into_iter().flat_map(|(_, files)| files).try_for_each(|(path, text)| fs_err::write(root.join(path), text))?;
    let mut visiting = Command::new("sh");
    visiting.args(["-c", program, ROOT, ENGINE]).arg(trial.home.path()).current_dir(root).through(trial.socket()?);
    visiting.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let visited = succeeded(visiting.within(Duration::from_mins(5)).await?)?;
    let delivered = json!({ "payloads": ["indigo"], "posted": 2 });
    assert_eq!(zirbana::decoding::read::<Value>(visited.as_bytes())?, json!({ "pages": ["amber", "amber"], "isDown": true, "jobs": [delivered, delivered] }));
    Ok(())
}
