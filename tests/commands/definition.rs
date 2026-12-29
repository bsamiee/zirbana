use core::{assert_matches, error::Error, num::NonZero};
use std::{io, path::Path};

use clap::ValueEnum;
use itertools::Itertools;
use rstest::rstest;
use serde_json::json;
use sysexits::ExitCode;
use zirbana::app::source::{Base, Source};
use zirbana::machine::{Capacity, Ssh};
use zirbana::{literal, project::Document, provider::DnsZone};
use zirbana_deployment::requests::development::Config;
use zirbana_deployment::requests::{Failure, Operation, OperationResult};
use zirbana_deployment::{FailureClass, Language};

use super::{CommandOutput, Project};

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
const JOBS_PY: &str = "from zirbana import daemon\nsecond = daemon(\"second\", command=[\"second\"], aliases=[\"daemon:second\"])\n";

// --- [TESTS] ---------------------------------------------------------------------------

// --- [INITIALIZATION]

#[rstest]
#[case::npm(
    &[("package.json", r#"{"type":"commonjs","name":"shop","scripts":{"start":"node server.js"}}"#), ("package-lock.json", r#"{"lockfileVersion":3,"packages":{"":{}}}"#), ("server.js", "")],
    Language::TypeScript
)]
#[case::pip(&[("requirements.txt", ""), ("main.py", "")], Language::Python)]
fn init_writes_a_runnable_definition_outside_the_sdk_checkout(#[case] files: &[(&str, &str)], #[case] language: Language) -> Result<(), Box<dyn Error>> {
    let project = Project::outside_checkout()?;
    let root = project.folder.path();
    let nested = root.join("assets");
    fs_err::create_dir_all(&nested)?;
    fs_err::write(root.join("index.html"), "private")?;
    files.iter().try_for_each(|(name, contents)| fs_err::write(root.join(name), contents))?;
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
#[case::typescript(&[("backend.ts", TWO_WRONG_TS), ("jobs.ts", JOBS_TS)])]
#[case::python(&[("backend.py", TWO_WRONG_PY), ("jobs.py", JOBS_PY)])]
fn every_refusal_names_the_line_that_wrote_its_value(#[case] files: &[(&str, &str); 2]) -> io::Result<()> {
    let project = Project::new(files)?;
    let answer = project.invoke::<Document>(Config::NAME, json!({}))?;
    let OperationResult::Failed { failure } = answer else { return Err(io::Error::other("accepted both self aliases")) };
    let named = failure.diagnostics.iter().map(|item| item.position.as_ref().map(|at| (Path::new(&at.file), at.line.get()))).sorted_unstable().collect_vec();
    let [backend, jobs] = files.map(|(file, _)| Path::new(file));
    assert_eq!((failure.class, failure.partial.as_ref(), named), (FailureClass::Refused, None, vec![Some((backend, 3)), Some((jobs, 2))]), "{failure:?}");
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
        ("team/backend.ts", r#"import { readFileSync } from "node:fs"; import { name } from "./part.ts"; console.log("said"); process.emitWarning("said");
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
