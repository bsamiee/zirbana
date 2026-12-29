use core::{assert_matches, error::Error, num::NonZero};
use std::fs::File;
use std::io::{self, Seek, Write};
use std::path::Path;

use clap::ValueEnum;
use itertools::Itertools;
use rstest::rstest;
use serde_json::{Value, json};
use sysexits::ExitCode;
use zirbana::app::source::{Base, Crate, Source};
use zirbana::diagnostics::Diagnostic;
use zirbana::machine::{Capacity, Ssh};
use zirbana::{literal, project::Document, provider::DnsZone};
use zirbana_configuration::Written;
use zirbana_deployment::FailureClass;
use zirbana_deployment::definition::Language;
use zirbana_deployment::requests::development::Config;
use zirbana_deployment::requests::{Failure, Operation, OperationResult};
use zirbana_project_tests::packages::nuget_config;

use super::{CommandOutput, Project, document};

// --- [FIXTURES] ------------------------------------------------------------------------

const TWO_WRONG_TS: &str = r#"import { backend, daemon, local } from "zirbana";
import { second } from "./jobs.ts";
const first = daemon("first", { command: ["first"], aliases: ["daemon:first"] });
export default backend("tools", local(first, second));
"#;
const JOBS_TS: &str = "import { daemon } from \"zirbana\";\nexport const second = daemon(\"second\", { command: [\"second\"], aliases: [\"daemon:second\"] });\n";
const TWO_WRONG_PY: &str = r#"from zirbana import backend, daemon, local
from jobs import second
first = daemon("first", command=["first"], aliases=["daemon:first"])
project = backend("tools", local(first, second))
"#;
const TWO_WRONG_CS: &str = r#"#:package Zirbana.Definition@*
#:include Jobs.cs
var first = Zirbana.Definition.Builders.Daemon("first", command: ["first"], aliases: ["daemon:first"]);
return Zirbana.Definition.Builders.Backend("tools", local: Zirbana.Definition.Builders.Local(daemons: [first, Jobs.Second])).Write(args);
"#;
const JOBS_CS: &str = r#"internal static class Jobs {
    public static readonly Zirbana.Definition.Daemon Second = Zirbana.Definition.Builders.Daemon("second", command: ["second"], aliases: ["daemon:second"]);
}
"#;
const TWO_WRONG_RS: &str = r#"---
[package]
edition = "2024"

[dependencies]
zirbana-declarations = "<version>"
---

mod jobs;

use zirbana_declarations::{Backend, backend, daemon, local};

fn main() -> Backend {
    let first = daemon("first").command(["first"]).aliases(["daemon:first"]);
    backend("tools").local(local().daemons([first, jobs::second()]))
}
"#;
const JOBS_RS: &str = "use zirbana_declarations::{Daemon, daemon};\npub fn second() -> Daemon { daemon(\"second\").command([\"second\"]).aliases([\"daemon:second\"]) }\n";
const JOBS_PY: &str = "from zirbana import daemon\nsecond = daemon(\"second\", command=[\"second\"], aliases=[\"daemon:second\"])\n";

const CENTRAL_PACKAGES: &str = "<Project><PropertyGroup><ManagePackageVersionsCentrally>true</ManagePackageVersionsCentrally></PropertyGroup></Project>";

fn input(text: &str) -> io::Result<File> {
    let mut file = tempfile::tempfile()?;
    file.write_all(text.as_bytes())?;
    file.rewind()?;
    Ok(file)
}

fn lock_packages(root: &Path) -> io::Result<()> {
    fs_err::create_dir_all(root.join(".zirbana"))?;
    fs_err::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../Cargo.lock"), root.join(".zirbana/Cargo.lock")).map(drop)
}

fn printed(answer: &CommandOutput) -> io::Result<Written> { answer.report(ExitCode::Ok) }

fn returned(answer: &CommandOutput) -> io::Result<Written> {
    match answer.report::<OperationResult<Written>>(ExitCode::Ok)? {
        OperationResult::Completed { result } => Ok(result),
        OperationResult::Failed { failure } => Err(io::Error::other(failure.message)),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [INITIALIZATION]

#[rstest]
#[case::npm(
    &[("package.json", r#"{"type":"commonjs","name":"shop","scripts":{"start":"node server.js"}}"#), ("package-lock.json", r#"{"lockfileVersion":3,"packages":{"":{}}}"#), ("server.js", "")],
    Language::TypeScript
)]
#[case::pip(&[("requirements.txt", ""), ("main.py", "")], Language::Python)]
#[case::csharp(&[("Shop.csproj", "<Project Sdk=\"Microsoft.NET.Sdk.Web\">\n</Project>\n"), ("Directory.Packages.props", CENTRAL_PACKAGES), ("Program.cs", "")], Language::CSharp)]
#[case::rust(
    &[
        ("Cargo.toml", "[package]\nname = \"shop\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[[bin]]\nname = \"shop\"\npath = \"main.rs\"\n"),
        ("Cargo.lock", "version = 4\n\n[[package]]\nname = \"shop\"\nversion = \"0.1.0\"\n"),
        ("main.rs", "fn main() {}\n"),
    ],
    Language::Rust
)]
fn init_writes_a_runnable_definition_outside_the_sdk_checkout(#[case] files: &[(&str, &str)], #[case] language: Language) -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[files, &[("index.html", "private"), ("assets/.keep", "")]].concat())?;
    let (root, nested) = (project.folder.path(), project.path("assets"));
    let host = "203.0.113.7";
    let written = project.engine(&["init", "--port", "8080", "--host", host, "--domain", "shop.example.com"]).output()?;
    assert_eq!(ExitCode::try_from(written.status), Ok(ExitCode::Ok), "{written:?}");
    let definition = root.join(language.file());
    let original = fs_err::read(&definition)?;
    let mut config = project.engine(&["config"]);
    let (source, alternate) = match language {
        Language::TypeScript => {
            let evaluator = project.home.path().join("bundle #1.ts");
            fs_err::os::unix::fs::symlink(concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/typescript/zirbana/evaluation.ts"), &evaluator)?;
            config.env("ZIRBANA_EVALUATOR", evaluator);
            (Base::Node("./".parse()?), Language::Python)
        }
        Language::Python => (Base::Python("./".parse()?), Language::TypeScript),
        Language::CSharp => {
            let excluded = "<Project Sdk=\"Microsoft.NET.Sdk.Web\">\n  <ItemGroup>\n    <Compile Remove=\"backend.cs\" />\n  </ItemGroup>\n</Project>\n";
            assert_eq!(fs_err::read_to_string(root.join("Shop.csproj"))?, excluded, "the project beside the definition compiles it no longer");
            fs_err::write(root.join("NuGet.Config"), nuget_config(Path::new(env!("CARGO_TARGET_TMPDIR")))?)?;
            (Base::Dotnet("./Shop.csproj".parse()?), Language::TypeScript)
        }
        Language::Rust => {
            lock_packages(root)?;
            (Base::Rust(Crate { bin: Some("shop".parse()?), .."./".parse()? }), Language::TypeScript)
        }
    };
    let other = alternate.to_possible_value().ok_or("definition language")?;
    let refused = project.engine(&["init", "--language", other.get_name()]).output()?;
    assert_matches!((ExitCode::try_from(refused.status), refused.stdout.as_slice()), (Ok(ExitCode::DataErr), []), "{refused:?}");
    assert_eq!((fs_err::read(definition)?, fs_err::exists(root.join(alternate.file()))?), (original, false));
    let document = CommandOutput::capture(config.current_dir(nested))?.report::<Document>(ExitCode::Ok)?;
    let [app] = document.apps.as_array::<1>().ok_or("expected a single runnable app")?;
    assert_eq!(app.source, Source::Base(source));
    assert_eq!(app.processes.get(&literal!(Name, "web")).and_then(|web| web.port), NonZero::new(8080));
    let production = document.environment(&literal!(Name, "production")).ok_or("missing deployment environment")?;
    let [machine] = production.machines.as_array::<1>().ok_or("expected one deployment machine")?;
    assert_eq!(machine.capacity, Capacity::Ssh(Ssh { host: host.parse()?, .. }));
    assert_eq!(production.ingress.as_ref().map(|ingress| &ingress.machine), Some(&machine.id));
    assert_eq!(production.zone, Some(DnsZone::External { id: "zone:shop.example.com".parse()? }));
    Ok(())
}

// --- [EVALUATION]

#[rstest]
#[case::typescript(&[("backend.ts", TWO_WRONG_TS), ("jobs.ts", JOBS_TS)], 3)]
#[case::python(&[("backend.py", TWO_WRONG_PY), ("jobs.py", JOBS_PY)], 3)]
#[case::csharp(&[("backend.cs", TWO_WRONG_CS), ("Jobs.cs", JOBS_CS)], 3)]
#[case::rust(&[("backend.rs", TWO_WRONG_RS), ("jobs.rs", JOBS_RS)], 14)]
fn every_refusal_names_the_line_that_wrote_its_value(#[case] files: &[(&str, &str); 2], #[case] first: u32) -> io::Result<()> {
    let project = Project::new(files)?;
    if files.iter().any(|(file, _)| *file == Language::CSharp.file()) {
        fs_err::write(project.path("NuGet.Config"), nuget_config(Path::new(env!("CARGO_TARGET_TMPDIR")))?)?;
    }
    lock_packages(project.folder.path())?;
    let answer = project.invoke::<Document>(Config::NAME, json!({}))?;
    let OperationResult::Failed { failure } = answer else { return Err(io::Error::other("accepted both self aliases")) };
    let named = failure.diagnostics.iter().map(|item| item.position.as_ref().map(|at| (at.file.as_path(), at.line.get()))).collect_vec();
    let [backend, jobs] = files.map(|(file, _)| Path::new(file));
    assert_eq!((failure.class, failure.partial.as_ref(), named), (FailureClass::Refused, None, vec![Some((backend, first)), Some((jobs, 2))]), "{failure:?}");
    Ok(())
}

#[test]
fn rust_projects_on_one_computer_each_get_their_own_definition() -> io::Result<()> {
    let head = "---\n[package]\nedition = \"2024\"\n\n[dependencies]\nzirbana-declarations = \"<version>\"\n---\n\nuse zirbana_declarations::{Backend, backend};\n\n";
    let [first, second] = ["tools", "billing"].map(|name| Project::new(&[("backend.rs", &format!("{head}fn main() -> Backend {{ backend({name:?}) }}\n"))]));
    let (first, second) = (first?, second?);
    [&first, &second].into_iter().try_for_each(|project| lock_packages(project.folder.path()))?;
    let evaluate = |project: &Project| CommandOutput::capture(project.engine(&["config"]).env("HOME", first.home.path()))?.report::<Value>(ExitCode::Ok);
    let documents = [&first, &second, &first].into_iter().map(evaluate).collect::<io::Result<Vec<_>>>()?;
    assert_eq!(documents.iter().map(|document| document.get("backend").and_then(Value::as_str)).collect_vec(), [Some("tools"), Some("billing"), Some("tools")]);
    Ok(())
}

#[rstest]
#[case::rejects(r#"Promise.reject(new Error("broke")); export default { schema: "<version>", backend: "tools" };"#)]
#[case::exits_after_writing(r#"export default { schema: "<version>", backend: "tools" }; process.exitCode = 3;"#)]
#[case::exits_before_writing("process.exit(0);")]
#[case::killed("process.kill(process.pid, 'SIGKILL');")]
fn a_failed_evaluator_never_publishes_a_definition(#[case] source: &str) -> io::Result<()> {
    let project = Project::new(&[("backend.ts", source)])?;
    let answer = project.engine(&["config"]).output()?;
    assert_matches!((ExitCode::try_from(answer.status), answer.stdout.as_slice()), (Ok(ExitCode::DataErr), []), "{answer:?}");
    Ok(())
}

#[test]
fn a_caller_receives_the_exception_that_ended_the_definition() -> io::Result<()> {
    let project = Project::new(&[("backend.ts", "throw new Error('no region is set');")])?;
    let answer = project.invoke::<Document>(Config::NAME, json!({}))?;
    let OperationResult::Failed { failure } = answer else { return Err(io::Error::other("accepted a definition that throws")) };
    assert!(failure.diagnostics.iter().any(|diagnostic| diagnostic.message.contains("no region is set")), "{failure:?}");
    Ok(())
}

// --- [COMPILED_DEFINITIONS]

#[rstest]
#[case::file(&["--definition", "../compiled.json", "generate", "--json"], "", printed)]
#[case::standard_input(&["--definition", "-", "generate", "--json"], "", printed)]
#[case::input_of_a_call(&["internal", "operation", "generate"], "{}\n", returned)]
fn a_compiled_definition_serves_its_folder_in_place_of_any_other(
    #[case] arguments: &[&str],
    #[case] ahead: &str,
    #[case] written: fn(&CommandOutput) -> io::Result<Written>,
) -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[
        ("backend.ts", "throw new Error('the definition of the folder above');"),
        ("compiled.json", r#"{ "schema": "<version>", "backend": "tools", "apps": [{ "id": "app:shop", "source": { "node": { "path": "./shop" } }, "settings": { "retries": 3 } }] }"#),
        ("team/shop/package.json", r#"{ "type": "module" }"#),
    ])?;
    let compiled = input(&format!("{ahead}{}", fs_err::read_to_string(project.path("compiled.json"))?))?;
    let answer = CommandOutput::capture(project.engine(arguments).current_dir(project.path("team")).stdin(compiled))?;
    let reader = fs_err::canonicalize(project.path("team/shop"))?.join("zirbana/resources.ts");
    assert_eq!(written(&answer)?, Written { files: vec![reader], ..Written::default() });
    Ok(())
}

#[rstest]
#[case::mcp(&["mcp"])]
#[case::operation(&["internal", "operation", Config::NAME])]
fn a_command_whose_requests_arrive_on_standard_input_takes_no_definition_from_it(#[case] command: &[&str]) -> Result<(), Box<dyn Error>> {
    let compiled = input(&serde_json::to_string(&Document::new(literal!(Name, "tools")))?)?;
    let answer = CommandOutput::capture(Project::new(&[])?.engine(&["--definition", "-"]).args(command).stdin(compiled))?;
    assert_matches!((&answer.status, &*answer.stdout), (Ok(ExitCode::Usage), ""), "{answer:?}");
    Ok(())
}

#[tokio::test]
async fn a_failure_suggests_no_command_that_needs_the_same_input_again() -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[])?;
    let _claim = project.claim("production").await?;
    let compiled = input(&document(&json!({ "environments": [{ "id": "environment:production" }] })))?;
    let refused = CommandOutput::capture(project.engine(&["--definition", "-", "apply", "production"]).stdin(compiled))?;
    assert_matches!((&refused.status, refused.stderr.lines().find(|line| line.starts_with("next:"))), (Ok(ExitCode::TempFail), None), "{refused:?}");
    Ok(())
}

#[rstest]
#[case::unknown_field(r#""machine": []"#)]
#[case::broken_rule(r#""local": { "daemons": [{ "id": "daemon:sync", "command": ["sync"], "aliases": ["daemon:sync"] }] }"#)]
fn a_compiled_definition_is_refused_as_an_evaluated_one_without_a_line(#[case] field: &str) -> io::Result<()> {
    let project = Project::new(&[("compiled.json", &format!(r#"{{ "schema": "<version>", "backend": "tools", {field} }}"#))])?;
    let asked = input("{}")?;
    let answer = CommandOutput::capture(project.engine(&["--definition", "compiled.json", "internal", "operation", Config::NAME]).stdin(asked))?;
    assert_matches!(
        answer.report::<OperationResult<Document>>(ExitCode::Ok)?,
        OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, partial: None, diagnostics: deref!([Diagnostic { position: None, .. }]), .. }) },
        "{answer:?}"
    );
    Ok(())
}

// --- [DISCOVERY]

#[test]
fn an_ambiguous_folder_runs_neither_definition() -> io::Result<()> {
    let project = Project::new(&[("backend.ts", "import { writeFileSync } from 'node:fs'; writeFileSync('evaluated', '');"), ("backend.py", "open('evaluated', 'w')")])?;
    let answer = project.invoke::<Document>(Config::NAME, json!({}))?;
    assert_matches!((answer, fs_err::exists(project.path("evaluated"))?), (OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, partial: None, .. }) }, false));
    Ok(())
}

#[rstest]
#[case::typescript("backend.ts")]
#[case::python("backend.py")]
#[case::csharp("backend.cs")]
#[case::rust("backend.rs")]
fn a_language_that_is_not_installed_is_unavailable(#[case] file: &str) -> io::Result<()> {
    let project = Project::new(&[(file, "")])?;
    let answer = project.engine(&["config"]).env("PATH", ".").output()?;
    assert_matches!((ExitCode::try_from(answer.status), answer.stdout.as_slice()), (Ok(ExitCode::Unavailable), []), "{answer:?}");
    Ok(())
}

#[rstest]
#[case::typescript(
    &[
        ("team/part.ts", "import { readFileSync } from 'node:fs'; export const name: string = readFileSync('name', 'utf8');"),
        ("team/backend.ts", r#"import { readFileSync } from "node:fs"; import { name } from "./part.ts"; console.log("said"); process.emitWarning("said"); setInterval(() => {}, 60_000);
            export default { schema: "<version>", backend: name + readFileSync(0, "utf8") };"#),
    ],
    &[("NODE_OPTIONS", "--no-experimental-strip-types"), ("NODE_NO_WARNINGS", "0")],
)]
#[case::python(
    &[
        ("team/part.py", "from pathlib import Path\nname = Path('name').read_text()\n"),
        ("team/backend.py", "import sys\nfrom part import name\nfrom zirbana import backend\nprint('said')\nproject = backend(name + sys.stdin.read())\n"),
    ],
    &[("PYTHONSAFEPATH", "1"), ("PYTHONINSPECT", "1")],
)]
fn a_command_in_an_app_evaluates_the_definition_from_its_root(#[case] files: &[(&str, &str)], #[case] settings: &[(&str, &str)]) -> io::Result<()> {
    let roots = [("backend.ts", "throw new Error('outer project');"), ("team/name", "tools"), ("team/apps/web/name", "wrong"), ("team/apps/web/backend.py/part", ""), ("input", "-from-input")];
    let project = Project::new(&[files, &roots].concat())?;
    let input = fs_err::File::open(project.path("input"))?.into_file();
    let answer = CommandOutput::capture(project.engine(&["config"]).current_dir(project.path("team/apps/web")).envs(settings.iter().copied()).stdin(input))?;
    assert_eq!(answer.report::<Document>(ExitCode::Ok)?, Document::new(literal!(Name, "tools")));
    Ok(())
}
