use core::{assert_matches, error::Error, iter, num::NonZero};
use std::{io, path::Path, process::Command};

use clap::ValueEnum;
use itertools::Itertools;
use rstest::rstest;
use serde_json::json;
use sysexits::ExitCode;
use zirbana::app::source::Source;
use zirbana::declaration::Lookup;
use zirbana::decoding::read;
use zirbana::diagnostics::Diagnostic;
use zirbana::machine::{Capacity, Ssh};
use zirbana::route::Ingress;
use zirbana::{literal, project::Document, provider::DnsZone};
use zirbana_configuration::Written;
use zirbana_deployment::definition::Language;
use zirbana_deployment::requests::development::Config;
use zirbana_deployment::requests::{Declaration, OperationResult};
use zirbana_deployment::{Failure, FailureClass};
use zirbana_project_tests::packages::nuget_config;

use super::{CommandOutput, Project, input};

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [MISTAKES]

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
return Zirbana.Definition.Builders.Backend("tools", [Zirbana.Definition.Builders.Local([first, Jobs.Second])]).Write(args);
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
    let first = daemon("first", "first").aliases("daemon:first");
    backend("tools").local(local().daemons([first, jobs::second()]))
}
"#;
const JOBS_RS: &str = "use zirbana_declarations::{Daemon, daemon};\npub fn second() -> Daemon { daemon(\"second\", \"second\").aliases(\"daemon:second\") }\n";
const JOBS_PY: &str = "from zirbana import daemon\nsecond = daemon(\"second\", command=[\"second\"], aliases=[\"daemon:second\"])\n";

// --- [APPS]

const CENTRAL_PACKAGES: &str = "<Project><PropertyGroup><ManagePackageVersionsCentrally>true</ManagePackageVersionsCentrally></PropertyGroup></Project>";

const SHOP: &str = "shop/zirbana/resources.ts";
const API: [&str; 2] = ["api/app_resources/__init__.py", "api/app_resources/connections.py"];

const TWO_APPS: [(&str, &str); 3] = [
    (
        "backend.ts",
        r#"export default { schema: "<version>", backend: "tools", apps: [
        { id: "app:shop", source: { node: { path: "./shop" } }, settings: { retries: 3 } },
        { id: "app:api", source: { python: { path: "./api" } } }
    ] };"#,
    ),
    ("shop/package.json", r#"{ "type": "module" }"#),
    ("api/main.py", ""),
];

fn provide_packages(project: &Project, language: Language) -> io::Result<()> {
    match language {
        Language::TypeScript | Language::Python => Ok(()),
        Language::CSharp => fs_err::write(project.path("NuGet.Config"), nuget_config(Path::new(env!("CARGO_TARGET_TMPDIR")))?),
        Language::Rust => {
            fs_err::create_dir_all(project.path(".zirbana"))?;
            fs_err::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../Cargo.lock"), project.path(".zirbana/Cargo.lock")).map(drop)
        }
    }
}

// --- [ANSWERS]

fn printed(answer: &CommandOutput) -> io::Result<Written> { answer.report(ExitCode::Ok) }

fn returned(answer: &CommandOutput) -> io::Result<Written> {
    match answer.report::<OperationResult<Written>>(ExitCode::Ok)? {
        OperationResult::Completed { result } => Ok(result),
        OperationResult::Failed { failure } => Err(io::Error::other(failure.message)),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [LANGUAGES]

#[rstest]
#[case::typescript(
    Language::TypeScript,
    &[("package.json", r#"{"type":"commonjs","name":"shop","scripts":{"start":"node server.js"}}"#), ("package-lock.json", r#"{"lockfileVersion":3,"packages":{"":{}}}"#), ("server.js", "")],
    r#"{ "node": { "path": "./" } }"#,
    &[],
    &[("backend.ts", TWO_WRONG_TS), ("jobs.ts", JOBS_TS)],
    3
)]
#[case::python(
    Language::Python,
    &[("requirements.txt", ""), ("main.py", "")],
    r#"{ "python": { "path": "./" } }"#,
    &[],
    &[("backend.py", TWO_WRONG_PY), ("jobs.py", JOBS_PY)],
    3
)]
#[case::csharp(
    Language::CSharp,
    &[("Shop.csproj", "<Project Sdk=\"Microsoft.NET.Sdk.Web\">\n</Project>\n"), ("Directory.Packages.props", CENTRAL_PACKAGES), ("Program.cs", "")],
    r#"{ "dotnet": { "path": "./Shop.csproj" } }"#,
    &[("Shop.csproj", "<Project Sdk=\"Microsoft.NET.Sdk.Web\">\n  <ItemGroup>\n    <Compile Remove=\"backend.cs\" />\n  </ItemGroup>\n</Project>\n")],
    &[("backend.cs", TWO_WRONG_CS), ("Jobs.cs", JOBS_CS)],
    3
)]
#[case::rust(
    Language::Rust,
    &[
        ("Cargo.toml", "[package]\nname = \"shop\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[[bin]]\nname = \"shop\"\npath = \"main.rs\"\n"),
        ("Cargo.lock", "version = 4\n\n[[package]]\nname = \"shop\"\nversion = \"0.1.0\"\n"),
        ("main.rs", "fn main() {}\n"),
    ],
    r#"{ "rust": { "path": "./", "bin": "shop" } }"#,
    &[],
    &[("backend.rs", TWO_WRONG_RS), ("jobs.rs", JOBS_RS)],
    14
)]
fn a_team_starts_in_its_language_and_reads_which_lines_of_the_next_backend_are_wrong(
    #[case] language: Language,
    #[case] files: &[(&str, &str)],
    #[case] source: &str,
    #[case] edited: &[(&str, &str)],
    #[case] mistaken: &[(&str, &str); 2],
    #[case] first: u32,
) -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[files, &[("index.html", "private"), ("assets/.keep", "")]].concat())?;
    let host = "203.0.113.7";
    let started = CommandOutput::capture(&mut project.engine(&["init", "--port", "8080", "--host", host, "--domain", "shop.example.com"]))?;
    assert_eq!(started.status, Ok(ExitCode::Ok), "{started:?}");
    for (file, text) in edited {
        assert_eq!(fs_err::read_to_string(project.path(file))?, *text, "the project beside the definition");
    }
    let definition = fs_err::read(project.path(language.file()))?;
    let other = Language::value_variants().iter().find(|other| **other != language).ok_or("one language")?;
    let name = other.to_possible_value().ok_or("a language without a name")?;
    let refused = CommandOutput::capture(&mut project.engine(&["init", "--language", name.get_name()]))?;
    assert_eq!(
        (&refused.status, refused.stdout.as_str(), fs_err::read(project.path(language.file()))?, fs_err::exists(project.path(other.file()))?),
        (&Ok(ExitCode::DataErr), "", definition, false),
        "{refused:?}"
    );

    provide_packages(&project, language)?;
    let evaluate = |folder: &str| CommandOutput::capture(project.engine(&["config"]).current_dir(project.path(folder)))?.report::<Document>(ExitCode::Ok);
    let document = evaluate("assets")?;
    let [app] = document.apps.as_array::<1>().ok_or("expected a single runnable app")?;
    assert_eq!((&app.source, app.processes.get(&literal!(Name, "web")).and_then(|web| web.port)), (&read::<Source>(source.as_bytes())?, NonZero::new(8080)));
    let production = document.environments.find(&literal!(Name, "production")).ok_or("missing deployment environment")?;
    let [machine] = production.machines.as_array::<1>().ok_or("expected one deployment machine")?;
    assert_eq!(machine.capacity, Capacity::Ssh(Ssh { host: host.parse()?, .. }));
    assert_eq!(production.ingress.iter().flat_map(Ingress::machines).collect::<Vec<_>>(), [&machine.id]);
    assert_eq!(production.zone, Some(DnsZone::External { id: "zone:shop.example.com".parse()? }));

    let next = Project::new(mistaken)?;
    provide_packages(&next, language)?;
    let mut asking = next.engine(&["internal", "operation", Config::ID]);
    let answer = CommandOutput::capture(asking.env("HOME", project.home.path()).stdin(input("{}")?))?.report::<OperationResult<Document>>(ExitCode::Ok)?;
    let OperationResult::Failed { failure } = answer else { return Err("accepted both self aliases".into()) };
    let lines = failure.diagnostics.iter().map(|item| item.position.as_ref().map(|at| (at.file.as_path(), at.line.get()))).collect_vec();
    let [backend, jobs] = mistaken.map(|(file, _)| Path::new(file));
    assert_eq!((failure.class, failure.partial.as_ref(), lines), (FailureClass::Refused, None, vec![Some((backend, first)), Some((jobs, 2))]), "{failure:?}");
    assert_eq!(evaluate(".")?, document, "beside another backend of the same computer");
    Ok(())
}

// --- [EVALUATION]

#[rstest]
#[case::leaves_a_failed_promise(r#"Promise.reject(new Error("broke")); export default { schema: "<version>", backend: "tools" };"#)]
#[case::exits_after_writing(r#"export default { schema: "<version>", backend: "tools" }; process.exitCode = 3;"#)]
#[case::exits_before_writing("process.exit(0);")]
#[case::is_killed("process.kill(process.pid, 'SIGKILL');")]
fn a_failed_evaluator_publishes_no_definition(#[case] source: &str) -> io::Result<()> {
    let answer = CommandOutput::capture(&mut Project::new(&[("backend.ts", source)])?.engine(&["config"]))?;
    assert_eq!((&answer.status, answer.stdout.as_str()), (&Ok(ExitCode::DataErr), ""), "{answer:?}");
    Ok(())
}

#[test]
fn a_caller_receives_the_exception_that_ended_the_definition() -> io::Result<()> {
    let answer = Project::new(&[("backend.ts", "throw new Error('no region is set');")])?.invoke::<Document>(Config::ID, &json!({}))?;
    let OperationResult::Failed { failure } = answer else { return Err(io::Error::other("accepted a definition that throws")) };
    assert!(failure.diagnostics.iter().any(|diagnostic| diagnostic.message.contains("no region is set")), "{failure:?}");
    Ok(())
}

#[rstest]
fn a_language_that_is_not_installed_is_unavailable(#[values("backend.ts", "backend.py", "backend.cs", "backend.rs")] file: &str) -> io::Result<()> {
    let answer = CommandOutput::capture(Project::new(&[(file, "")])?.engine(&["config"]).env("PATH", "."))?;
    assert_eq!((&answer.status, answer.stdout.as_str()), (&Ok(ExitCode::Unavailable), ""), "{answer:?}");
    Ok(())
}

#[test]
fn an_ambiguous_folder_runs_neither_definition() -> io::Result<()> {
    let project = Project::new(&[("backend.ts", "import { writeFileSync } from 'node:fs'; writeFileSync('evaluated', '');"), ("backend.py", "open('evaluated', 'w')")])?;
    let answer = CommandOutput::capture(&mut project.engine(&["config"]))?;
    assert_eq!((&answer.status, fs_err::exists(project.path("evaluated"))?), (&Ok(ExitCode::DataErr), false), "{answer:?}");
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
#[case::unknown_field(r#""machine": []"#)]
#[case::broken_rule(r#""local": { "daemons": [{ "id": "daemon:sync", "command": ["sync"], "aliases": ["daemon:sync"] }] }"#)]
fn a_compiled_definition_is_refused_as_an_evaluated_one_without_a_line(#[case] field: &str) -> io::Result<()> {
    let project = Project::new(&[("compiled.json", &format!(r#"{{ "schema": "<version>", "backend": "tools", {field} }}"#))])?;
    let asked = input("{}")?;
    let answer = CommandOutput::capture(project.engine(&["--definition", "compiled.json", "internal", "operation", Config::ID]).stdin(asked))?;
    assert_matches!(
        answer.report::<OperationResult<Document>>(ExitCode::Ok)?,
        OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, partial: None, diagnostics: deref!([Diagnostic { position: None, .. }]), .. }) },
        "{answer:?}"
    );
    Ok(())
}

#[rstest]
#[case::under_in_and_behind_the_arguments(&[], true, true)]
#[case::on_the_command_line_and_under_in(&["--definition", "compiled.json"], true, false)]
#[case::on_the_command_line_and_behind_the_arguments(&["--definition", "compiled.json"], false, true)]
fn a_call_that_brings_two_definitions_is_refused(#[case] chosen: &[&str], #[case] is_within: bool, #[case] is_behind: bool) -> Result<(), Box<dyn Error>> {
    let definition = json!(Document::new(literal!(Name, "tools")));
    let project = Project::new(&[("compiled.json", &definition.to_string())])?;
    let arguments = if is_within { json!({ "in": { "definition": definition } }) } else { json!({}) };
    let asked = input(&if is_behind { format!("{arguments}\n{definition}") } else { arguments.to_string() })?;
    let answer = CommandOutput::capture(project.engine(chosen).args(["internal", "operation", Config::ID]).stdin(asked))?;
    assert_matches!(answer.report::<OperationResult<Document>>(ExitCode::Ok)?, OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, partial: None, .. }) }, "{answer:?}");
    Ok(())
}

#[rstest]
#[case::server(&["mcp"])]
#[case::call(&["internal", "operation", Config::ID])]
fn a_command_whose_requests_arrive_on_standard_input_takes_no_definition_from_it(#[case] command: &[&str]) -> Result<(), Box<dyn Error>> {
    let compiled = input(&serde_json::to_string(&Document::new(literal!(Name, "tools")))?)?;
    let answer = CommandOutput::capture(Project::new(&[])?.engine(&["--definition", "-"]).args(command).stdin(compiled))?;
    assert_eq!((&answer.status, answer.stdout.as_str()), (&Ok(ExitCode::Usage), ""), "{answer:?}");
    Ok(())
}

// --- [READERS]

#[test]
fn generation_resumes_after_interruption_and_keeps_readers_out_of_git() -> io::Result<()> {
    let project = Project::new(&[&TWO_APPS[..], &[("shop/zirbana/..gitignore.a1b2c3", "")]].concat())?;
    let git = |args: &[&str]| Command::new("git").args(args).current_dir(&project.folder).env("GIT_CONFIG_GLOBAL", "/dev/null").output();
    let initialized = git(&["init", "--quiet"])?;
    assert_eq!(ExitCode::try_from(initialized.status), Ok(ExitCode::Ok), "{initialized:?}");
    let root = fs_err::canonicalize(&project.folder)?;
    let written = printed(&CommandOutput::capture(&mut project.engine(&["generate", "--json"]))?)?;
    assert_eq!(written, Written { files: iter::chain([SHOP], API).map(|file| root.join(file)).collect(), ..Written::default() });
    let listed = git(&["ls-files", "--others", "--exclude-standard", "--", "shop/zirbana", "api/app_resources", ".zirbana"])?;
    assert_matches!((ExitCode::try_from(listed.status), listed.stdout.as_slice()), (Ok(ExitCode::Ok), []), "{listed:?}");
    let consumer = "import { resources } from './zirbana/resources.ts'; console.log(JSON.stringify(resources().retries));";
    let retries = 11_u32;
    let consumed = CommandOutput::capture(Command::new("node").args(["--input-type=module", "--eval", consumer]).current_dir(project.path("shop")).env("ZIRBANA_RETRIES", retries.to_string()))?;
    assert_eq!(consumed.report::<u32>(ExitCode::Ok)?, retries);
    Ok(())
}
