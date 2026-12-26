use std::io;

use rstest::rstest;
use serde_json::json;

use super::{CommandOutput, Project, parse_json};

// --- [FIXTURES] ------------------------------------------------------------------------

const TWO_WRONG_TS: &str = r#"import { backend, daemon, local } from "zirbana";
import { second } from "./jobs.ts";
const first = daemon("first", { command: ["first"], aliases: ["daemon:first"] });
export default backend("tools", local(first, second));
"#;
const JOBS_TS: &str = "import { daemon } from \"zirbana\";\n\nexport const second = daemon(\"second\", { command: [\"second\"], aliases: [\"daemon:second\"] });\n";
const TWO_WRONG_PY: &str = r#"from zirbana import backend, daemon, local
from jobs import second
first = daemon("first", command=["first"], aliases=["daemon:first"])
project = backend("tools", local(first, second))
"#;
const JOBS_PY: &str = "from zirbana import daemon\n\nsecond = daemon(\"second\", command=[\"second\"], aliases=[\"daemon:second\"])\n";

const EMPTY: &str = r#"export default { schema: "<version>", backend: "tools" };"#;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::typescript(&[("backend.ts", TWO_WRONG_TS), ("jobs.ts", JOBS_TS)], ["backend.ts:3", "jobs.ts:3"])]
#[case::python(&[("backend.py", TWO_WRONG_PY), ("jobs.py", JOBS_PY)], ["backend.py:3", "jobs.py:3"])]
fn every_refusal_names_the_line_that_wrote_its_value(#[case] files: &[(&str, &str)], #[case] lines: [&str; 2]) -> io::Result<()> {
    let project = Project::new(files)?;
    let answer = CommandOutput::capture(&mut project.engine(&["plan"]))?;
    let mut named = answer.stderr.lines().filter_map(|line| line.split_once("written at ")?.1.split(": ").next()).collect::<Vec<_>>();
    named.sort_unstable();
    assert_eq!((answer.status, answer.stdout.as_str(), named), (Some(65), "", lines.to_vec()), "{}", answer.stderr);
    Ok(())
}

#[rstest]
#[case::throws("throw new Error('broke');", 65)]
#[case::rejects(r#"Promise.reject(new Error("broke")); export default { schema: "<version>", backend: "tools" };"#, 65)]
#[case::exits_by_its_own_status(r#"export default { schema: "<version>", backend: "tools" }; console.error("broke"); process.exitCode = 3;"#, 65)]
#[case::exits_before_its_document("console.error('broke'); process.exit(0);", 65)]
#[case::exports_nothing("console.log('broke');", 65)]
#[case::is_killed("console.error('broke'); process.kill(process.pid, 'SIGKILL');", 65)]
fn a_definition_that_fails_says_so_itself_and_leaves_standard_output_empty(#[case] source: &str, #[case] status: i32) -> io::Result<()> {
    let project = Project::new(&[("backend.ts", source)])?;
    let answer = CommandOutput::capture(&mut project.engine(&["config"]))?;
    let last = answer.stderr.lines().last().unwrap_or_default();
    assert_eq!((answer.status, answer.stdout.as_str(), answer.stderr.contains("broke"), last.contains("`backend.ts`")), (Some(status), "", true, true), "{}", answer.stderr);
    Ok(())
}

#[rstest]
#[case::none(&[], 65)]
#[case::both(&[("backend.ts", "import { writeFileSync } from 'node:fs'; writeFileSync('evaluated', '');"), ("backend.py", "open('evaluated', 'w')")], 65)]
#[case::a_folder(&[("backend.py/part", "")], 65)]
fn a_folder_without_one_definition_is_refused_before_anything_runs(#[case] files: &[(&str, &str)], #[case] status: i32) -> io::Result<()> {
    let project = Project::new(files)?;
    let answer = CommandOutput::capture(&mut project.engine(&["config"]))?;
    assert_eq!((answer.status, answer.stdout.as_str(), fs_err::exists(project.path("evaluated"))?), (Some(status), "", false), "{}", answer.stderr);
    Ok(())
}

#[rstest]
#[case::typescript("backend.ts")]
#[case::python("backend.py")]
fn a_language_that_is_not_installed_is_unavailable(#[case] file: &str) -> io::Result<()> {
    let project = Project::new(&[(file, EMPTY)])?;
    let answer = CommandOutput::capture(project.engine(&["config"]).env("PATH", "."))?;
    assert_eq!((answer.status, answer.stdout.as_str()), (Some(69), ""), "{}", answer.stderr);
    Ok(())
}

#[rstest]
#[case::typescript(
    &[
        ("part.ts", "export const name: string = 'tools';"),
        ("backend.ts", r#"import { readFileSync } from "node:fs"; import { name } from "./part.ts"; console.log("said"); process.emitWarning("said");
            export default { schema: "<version>", backend: name + readFileSync(0, "utf8") };"#),
    ],
    &[("NODE_OPTIONS", "--no-experimental-strip-types"), ("NODE_NO_WARNINGS", "0")],
    2,
)]
#[case::python(
    &[("part.py", "name = 'tools'\n"), ("backend.py", "import sys\nfrom part import name\nfrom zirbana import backend\nprint('said')\nproject = backend(name + sys.stdin.read())\n")],
    &[("PYTHONSAFEPATH", "1"), ("PYTHONINSPECT", "1")],
    1,
)]
fn a_document_depends_on_the_definition_alone(#[case] files: &[(&str, &str)], #[case] settings: &[(&str, &str)], #[case] said: usize) -> io::Result<()> {
    let project = Project::new(&[files, &[("input", "-from-input")]].concat())?;
    let input = fs_err::File::open(project.path("input"))?.into_file();
    let answer = CommandOutput::capture(project.engine(&["config"]).envs(settings.iter().copied()).stdin(input))?;
    let document = parse_json(&answer.stdout)?;
    assert_eq!((document, answer.stderr.matches("said").count()), (json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": "tools" }), said), "{}", answer.stderr);
    Ok(())
}
