use core::num::NonZero;
use std::io;
use std::path::Path;

use clap::ValueEnum;
use rstest::rstest;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::process::Command;
use zirbana::decoding::read;
use zirbana::{literal, project::Document};
use zirbana_accounts_tests::Outcome;
use zirbana_configuration::Written;
use zirbana_declarations::{Source, app, backend, dotnet, environment, external_zone, ingress, machine, node, python, rust, ssh};
use zirbana_deployment::definition::Language;
use zirbana_deployment::requests::Operation;
use zirbana_deployment::requests::development::Config;
use zirbana_deployment::{Failure, FailureClass};
use zirbana_project_tests::document;
use zirbana_project_tests::packages::nuget_config;

use super::{Invocation, Project, failure, input, module};

// --- [VALUES] --------------------------------------------------------------------------

const FILE: &[&str] = &["--definition", "compiled.json"];

// --- [OPERATIONS] ----------------------------------------------------------------------

fn lines(failure: &Failure<Document>) -> Vec<Option<(&Path, u32)>> { failure.diagnostics.iter().map(|item| item.position.as_ref().map(|at| (at.file.as_path(), at.line.get()))).collect() }

// --- [FIXTURES] ------------------------------------------------------------------------

fn provide_packages(project: &Project, language: Language) -> io::Result<()> {
    match language {
        Language::TypeScript | Language::Python => Ok(()),
        Language::CSharp => project.write("NuGet.Config", &nuget_config(Path::new(env!("CARGO_TARGET_TMPDIR")))?),
        Language::Rust => project.write(".zirbana/Cargo.lock", &fs_err::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../Cargo.lock"))?),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [LANGUAGES]

#[rstest]
#[case::typescript(
    Language::TypeScript,
    &[("package.json", r#"{"type":"commonjs","name":"shop","scripts":{"start":"node server.js"}}"#), ("package-lock.json", r#"{"lockfileVersion":3,"packages":{"":{}}}"#), ("server.js", "")],
    node("./").into()
)]
#[case::python(Language::Python, &[("requirements.txt", ""), ("main.py", "")], python("./").into())]
#[case::csharp(
    Language::CSharp,
    &[
        ("Shop.csproj", "<Project Sdk=\"Microsoft.NET.Sdk.Web\">\n</Project>\n"),
        ("Directory.Packages.props", "<Project><PropertyGroup><ManagePackageVersionsCentrally>true</ManagePackageVersionsCentrally></PropertyGroup></Project>"),
        ("Program.cs", ""),
    ],
    dotnet("./Shop.csproj").into()
)]
#[case::rust(
    Language::Rust,
    &[
        ("Cargo.toml", "[package]\nname = \"shop\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[[bin]]\nname = \"shop\"\npath = \"main.rs\"\n"),
        ("Cargo.lock", "version = 4\n\n[[package]]\nname = \"shop\"\nversion = \"0.1.0\"\n"),
        ("main.rs", "fn main() {}\n"),
    ],
    rust("./").bin("shop").into()
)]
#[tokio::test]
async fn a_team_starts_in_its_language_and_reads_which_line_of_the_next_backend_is_wrong(#[case] language: Language, #[case] files: &[(&str, &str)], #[case] source: Source) -> Outcome {
    let project = Project::new(&[files, &[("index.html", "private"), ("assets/.keep", "")]].concat())?;
    project.engine(&["init", "--port", "8080", "--host", "203.0.113.7", "--domain", "shop.example.com"]).text().await?;
    let written = fs_err::read_to_string(project.path(language.file()))?;
    project.engine(&["init", "--language", "rust"]).start()?.unanswered(ExitCode::DataErr).await?;
    let held = Language::value_variants().iter().map(|other| Ok(fs_err::exists(project.path(other.file()))?.then_some(*other))).filter_map(Result::transpose);
    assert_eq!((held.collect::<io::Result<Vec<_>>>()?, fs_err::read_to_string(project.path(language.file()))?), (vec![language], written.clone()), "after a second start");

    provide_packages(&project, language)?;
    let evaluate = async |folder: &str| project.engine(&["config"]).current_dir(project.path(folder)).answer::<Document>().await;
    let evaluated = evaluate("assets").await?;
    let server = machine("server", ssh("203.0.113.7"));
    let production = environment("production").machines(&server).ingress(ingress(&server)).zone(external_zone("shop.example.com"));
    let expected = document(&backend("tools").apps(app("shop", source)).environments(production))?;
    let [app] = evaluated.apps.as_array::<1>().ok_or("expected a single runnable app")?;
    let port = app.processes.get(&literal!(Name, "web")).and_then(|web| web.port);
    assert_eq!((Some(&app.source), port), (expected.apps.first().map(|app| &app.source), NonZero::new(8080)));
    assert_eq!(evaluated.environments, expected.environments);

    let mistaken = written.replace(r#""production""#, r#""local""#);
    let next = Project::new(&[(language.file(), &mistaken)])?;
    provide_packages(&next, language)?;
    let refused = failure(next.engine(&["internal", "operation", Config::ID]).env("HOME", project.home.path()).stdin(input("{}")?).start()?.answer().await?)?;
    let line = mistaken.lines().zip(1..).find_map(|(line, number)| line.contains(r#""local""#).then_some(number));
    assert_eq!((refused.class, refused.partial.as_ref(), lines(&refused)), (FailureClass::Refused, None, vec![line.map(|line| (Path::new(language.file()), line))]), "{refused:?}\n{mistaken}");
    assert_eq!(evaluate(".").await?, evaluated, "beside another backend of the same computer");
    Ok(())
}

#[tokio::test]
async fn a_project_builds_without_the_definition_beside_it() -> Outcome {
    let project = Project::new(&[("Shop.csproj", "<Project Sdk=\"Microsoft.NET.Sdk.Web\">\n</Project>\n"), ("Program.cs", "")])?;
    project.engine(&["init"]).text().await?;
    let excluded = "<Project Sdk=\"Microsoft.NET.Sdk.Web\">\n  <ItemGroup>\n    <Compile Remove=\"backend.cs\" />\n  </ItemGroup>\n</Project>\n";
    assert_eq!(fs_err::read_to_string(project.path("Shop.csproj"))?, excluded);
    Ok(())
}

// --- [EVALUATION]

#[tokio::test]
async fn each_mistake_of_a_definition_is_refused_at_its_own_line() -> Outcome {
    let project = Project::new(&[
        (
            "backend.ts",
            "import { backend, daemon, local } from 'zirbana';\nimport { second } from './jobs.ts';\nconst first = daemon('first', { command: ['first'], aliases: ['daemon:first'] });\n\
                export default backend('tools', local(first, second));\n",
        ),
        ("jobs.ts", "import { daemon } from 'zirbana';\nexport const second = daemon('second', { command: ['second'], aliases: ['daemon:second'] });\n"),
    ])?;
    let refused = failure(project.invoke(Config::ID, &json!({})).await?)?;
    assert_eq!(lines(&refused), [("backend.ts", 3), ("jobs.ts", 2)].map(|(file, line)| Some((Path::new(file), line))), "{refused:?}");
    Ok(())
}

#[rstest]
#[case::leaves_a_failed_promise(r#"Promise.reject(new Error("broke")); export default { schema: "<version>", backend: "tools" };"#)]
#[case::exits_after_writing(r#"export default { schema: "<version>", backend: "tools" }; process.exitCode = 3;"#)]
#[case::exits_before_writing("process.exit(0);")]
#[case::is_killed("process.kill(process.pid, 'SIGKILL');")]
#[tokio::test]
async fn a_failed_evaluator_publishes_no_definition(#[case] source: &str) -> Outcome {
    Project::new(&[("backend.ts", source)])?.engine(&["config"]).start()?.unanswered(ExitCode::DataErr).await.map(drop)
}

#[tokio::test]
async fn a_caller_receives_the_exception_that_ended_the_definition() -> Outcome {
    let refused = failure(Project::new(&[("backend.ts", "throw new Error('no region is set');")])?.invoke::<Document>(Config::ID, &json!({})).await?)?;
    assert!(refused.diagnostics.iter().any(|diagnostic| diagnostic.message.contains("no region is set")), "{refused:?}");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_language_that_is_not_installed_is_unavailable(#[values(Language::TypeScript, Language::Python, Language::CSharp, Language::Rust)] language: Language) -> Outcome {
    Project::new(&[(language.file(), "")])?.engine(&["config"]).env("PATH", ".").start()?.unanswered(ExitCode::Unavailable).await.map(drop)
}

#[tokio::test]
async fn an_ambiguous_folder_runs_neither_definition() -> Outcome {
    let project = Project::new(&[("backend.ts", "import { writeFileSync } from 'node:fs'; writeFileSync('evaluated', '');"), ("backend.py", "open('evaluated', 'w')")])?;
    let refusal = project.engine(&["config"]).refused(ExitCode::DataErr).await?;
    assert!(!fs_err::exists(project.path("evaluated"))?, "{refusal}");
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
#[tokio::test]
async fn a_command_in_an_app_evaluates_the_definition_from_its_root(#[case] files: &[(&str, &str)], #[case] settings: &[(&str, &str)]) -> Outcome {
    let roots = [("backend.ts", "throw new Error('outer project');"), ("team/name", "tools"), ("team/apps/web/name", "wrong"), ("team/apps/web/backend.py/part", "")];
    let project = Project::new(&[files, &roots].concat())?;
    let evaluated = project.engine(&["config"]).current_dir(project.path("team/apps/web")).envs(settings.iter().copied()).stdin(input("-from-input")?).answer::<Document>().await?;
    assert_eq!(evaluated, Document::new(literal!(Name, "tools")));
    Ok(())
}

// --- [COMPILED_DEFINITIONS]

#[rstest]
#[case::file(&["--definition", "../compiled.json", "generate"], |_: &Value| String::new())]
#[case::standard_input(&["--definition", "-", "generate"], Value::to_string)]
#[case::input_behind_the_arguments(&["internal", "operation", "generate"], |definition: &Value| format!("{{}}\n{definition}"))]
#[case::under_in(&["internal", "operation", "generate"], |definition: &Value| json!({ "in": { "definition": definition } }).to_string())]
#[tokio::test]
async fn a_compiled_definition_serves_its_folder_in_place_of_any_other(#[case] arguments: &[&str], #[case] asked: fn(&Value) -> String) -> Outcome {
    let definition = backend("tools").apps(app("shop", node("./shop")).settings("retries", 3)).document()?;
    let files = [("backend.ts", "throw new Error('the definition of the folder above');"), ("compiled.json", &definition.to_string()), ("team/shop/package.json", r#"{ "type": "module" }"#)];
    let project = Project::new(&files)?;
    let answer = project.engine(arguments).current_dir(project.path("team")).stdin(input(&asked(&definition))?).text().await?;
    assert!(fs_err::exists(project.path("team/shop/zirbana/resources.ts"))?, "{answer}");
    Ok(())
}

#[rstest]
#[case::with_an_unknown_field(r#""machine": [], "#, FILE, |_: &str| "{}".to_owned(), 1)]
#[case::with_a_broken_rule(r#""local": { "daemons": [{ "id": "daemon:sync", "command": ["sync"], "aliases": ["daemon:sync"] }] }, "#, FILE, |_: &str| "{}".to_owned(), 1)]
#[case::under_in_and_behind_the_arguments("", &[], |definition: &str| format!(r#"{{ "in": {{ "definition": {definition} }} }}{}{definition}"#, '\n'), 0)]
#[case::in_a_file_and_under_in("", FILE, |definition: &str| format!(r#"{{ "in": {{ "definition": {definition} }} }}"#), 0)]
#[case::in_a_file_and_behind_the_arguments("", FILE, |definition: &str| format!("{{}}\n{definition}"), 0)]
#[tokio::test]
async fn a_compiled_definition_that_is_wrong_or_stated_twice_is_refused_without_a_line(
    #[case] fields: &str,
    #[case] chosen: &[&str],
    #[case] asked: fn(&str) -> String,
    #[case] diagnostics: usize,
) -> Outcome {
    let definition = format!(r#"{{ {fields}"schema": "{}", "backend": "tools" }}"#, env!("CARGO_PKG_VERSION"));
    let project = Project::new(&[("compiled.json", &definition)])?;
    let refused = failure::<Document>(project.engine(chosen).args(["internal", "operation", Config::ID]).stdin(input(&asked(&definition))?).start()?.answer().await?)?;
    assert_eq!((refused.class, refused.partial.as_ref(), lines(&refused)), (FailureClass::Refused, None, vec![None; diagnostics]), "{refused:?}");
    Ok(())
}

#[rstest]
#[case::server(&["mcp"])]
#[case::call(&["internal", "operation", Config::ID])]
#[tokio::test]
async fn a_command_whose_requests_arrive_on_standard_input_takes_no_definition_from_it(#[case] command: &[&str]) -> Outcome {
    let compiled = input(&backend("tools").document()?.to_string())?;
    Project::new(&[])?.engine(&["--definition", "-"]).args(command).stdin(compiled).start()?.unanswered(ExitCode::Usage).await.map(drop)
}

// --- [READERS]

#[tokio::test]
async fn generation_resumes_after_interruption_and_keeps_readers_out_of_git() -> Outcome {
    let apps = [app("shop", node("./shop")).settings("retries", 3), app("api", python("./api"))];
    let definition = module(&backend("tools").apps(&apps))?;
    let project = Project::new(&[("backend.ts", &definition), ("shop/package.json", r#"{ "type": "module" }"#), ("api/main.py", ""), ("shop/zirbana/..gitignore.a1b2c3", "")])?;
    let git = |arguments: &[&str]| {
        let mut command = Command::new("git");
        command.args(arguments).current_dir(&project.folder).env("GIT_CONFIG_GLOBAL", "/dev/null");
        command
    };
    git(&["init", "--quiet"]).status().await?.exit_ok()?;
    let (root, written) = (fs_err::canonicalize(&project.folder)?, project.engine(&["generate"]).answer::<Written>().await?);
    let files = ["shop/zirbana/resources.ts", "api/app_resources/__init__.py", "api/app_resources/connections.py"].map(|file| root.join(file));
    assert_eq!(written, Written { files: files.to_vec(), ..Written::default() });
    let listed = git(&["ls-files", "--others", "--exclude-standard", "--", "shop/zirbana", "api/app_resources", ".zirbana"]).output().await?;
    assert_eq!((listed.status.success(), listed.stdout.as_slice()), (true, [].as_slice()), "{listed:?}");

    let consumer = "import { resources } from './zirbana/resources.ts'; console.log(JSON.stringify(resources().retries));";
    let consumed = Command::new("node").args(["--input-type=module", "--eval", consumer]).current_dir(project.path("shop")).env("ZIRBANA_RETRIES", "11").output().await?;
    assert_eq!(read::<u32>(&consumed.stdout).ok(), Some(11), "{consumed:?}");
    Ok(())
}
