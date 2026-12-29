use core::error::Error;
use core::time::Duration;
use std::path::Path;
use std::process::Stdio;

use rstest::rstest;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::timeout;
use zirbana::app::App;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::project::Document;
use zirbana_configuration::{Library, Reader, Target};

use crate::support::checkout::Checkout;
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::fixtures::emptied;
use crate::support::{BUSYBOX, ENGINE, own_home, succeeded};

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

const PAGE: &str = "mkdir -p /tmp/page && echo amber >/tmp/page/index.html && exec httpd -f -p 8080 -h /tmp/page";

// --- [FIXTURES] ------------------------------------------------------------------------

fn declared(name: &str, signed: &Value, processes: &Value) -> Value {
    let resources = json!({ "db": { "postgres": {} }, "signed": signed });
    json!({ "id": format!("app:{name}"), "source": { "image": { "reference": BUSYBOX } }, "resources": resources, "processes": processes })
}

fn apps() -> [(&'static str, Value); 2] {
    let worker = json!({ "entry": ["sleep", "infinity"] });
    let served = json!({ "web": { "entry": ["sh", "-c", PAGE], "port": 8080 }, "order-worker": worker });
    [
        ("shop", declared("shop", &json!({ "queue": { "name": "signed" } }), &served)),
        ("archive", declared("archive", &json!({ "receive": { "queue": { "name": "signed" } } }), &json!({ "worker": worker }))),
    ]
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::typescript(Target::TypeScript, "ts", &["node", concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/host/fixtures/visit.ts")])]
#[case::python(Target::Python, "py", &[concat!(env!("CARGO_MANIFEST_DIR"), "/../.venv/bin/python"), concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/host/fixtures/visit.py")])]
#[case::csharp(Target::CSharp, "g.cs", &["dotnet", "bin/Debug/net11.0/Visit.dll"])]
#[tokio::test]
async fn a_test_visits_an_app_whose_processes_end_and_works_both_sides_of_a_queue(#[case] target: Target, #[case] extension: &str, #[case] command: &[&str]) -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "sdks")?;
    let (scope, root) = (own_home(&docker, trial.home.path())?, trial.root.path());
    trial.define(&json!({ "apps": apps().map(|(_, app)| app) }))?;
    for (name, app) in apps() {
        let app = serde_path_to_error::deserialize::<_, App>(app)?;
        let reader = Reader { path: format!("{name}.{extension}").into(), target, library: Library::Referenced, .. };
        reader.render(&Document::new(literal!(Name, "sdks")), &app).into_iter().try_for_each(|(path, text)| fs_err::write(root.join(path), text))?;
    }
    if target == Target::CSharp {
        fs_err::write(root.join("Visit.csproj"), PROJECT)?;
        Command::new("dotnet").args(["build", "--nologo", "--disable-build-servers"]).current_dir(root).status().await?.exit_ok()?;
    }
    let (program, arguments) = command.split_first().ok_or("a program")?;
    let modules = format!("{}:{}", Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/python/zirbana/python")).display(), root.display());
    let mut visiting = Command::new(program);
    visiting.args(arguments).arg(ENGINE).current_dir(root).env("HOME", trial.home.path()).env("DOCKER_HOST", docker_host()?).env("PYTHONPATH", modules);
    let visited = succeeded(timeout(Duration::from_mins(3), visiting.stdin(Stdio::null()).kill_on_drop(true).output()).await??)?;

    assert_eq!(read::<Value>(visited.as_bytes())?, json!({ "pages": ["amber", "amber"], "isDown": true, "jobs": [["indigo"], ["indigo"]] }));
    emptied(&docker, &scope).await
}
