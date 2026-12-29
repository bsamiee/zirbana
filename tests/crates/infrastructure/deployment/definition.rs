use core::{error::Error, iter};
use std::collections::BTreeMap;
use std::path::Path;

use itertools::Itertools;
use rstest::rstest;
use tempfile::TempDir;
use zirbana::project::Version;
use zirbana_build::Edit;
use zirbana_deployment::definition::Definition;
use zirbana_deployment::host::{Host, Run};

use crate::environments::{host, runtime};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn evaluated(host: &Host) -> Result<Definition, Box<dyn Error>> {
    const SDKS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../sdks");
    let evaluators = [("ZIRBANA_EVALUATOR", "typescript/zirbana/evaluation.ts"), ("PYTHONPATH", "python/zirbana/python")].map(|(name, path)| (name, Some(format!("{SDKS}/{path}"))));
    temp_env::with_vars(evaluators, || Ok(runtime()?.block_on(Definition::load(&Run::new("config", host.started), host))?))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::typescript(
    &[
        ("team/backend.ts", r#"import { execFileSync } from "node:child_process"; import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs"; import { name } from "./part.ts";
            readdirSync("apps"); writeFileSync("written.txt", readFileSync("../shared.txt")); if (existsSync("program")) execFileSync("true");
            export default { schema: "<version>", backend: name };"#),
        ("team/part.ts", "export const name = 'tools';"),
        ("team/package.json", "{}"),
    ],
    ["part.ts", "package.json"],
    Some("program"),
)]
#[case::python(
    &[
        ("team/backend.py", "from pathlib import Path\nimport subprocess\nfrom part import name\nfrom zirbana import backend\n\
            Path('written.txt').write_text(Path('../shared.txt').read_text())\nif Path('program').is_file():\n    subprocess.run(['true'], check=True)\nproject = backend(name)\n"),
        ("team/part.py", "name = 'tools'\n"),
        ("team/pyproject.toml", ""),
    ],
    ["part.py", "pyproject.toml"],
    None,
)]
fn an_edit_affects_the_definition_that_read_the_file_or_ran_a_program(
    #[case] files: &[(&str, &str)],
    #[case] names: [&str; 2],
    #[case] tested: Option<&str>,
    #[values(false, true)] runs_a_program: bool,
) -> Result<(), Box<dyn Error>> {
    let ([part, manifest], folder) = (names, TempDir::new()?);
    let checkout = fs_err::canonicalize(folder.path())?;
    let read = [("shared.txt", ""), ("team/site/index.html", ""), ("team/apps/web/server.js", ""), ("team/.git", ""), (manifest, "{}")];
    let program = runs_a_program.then_some(("team/program", ""));
    iter::chain(files.iter().copied(), iter::chain(read, program)).try_for_each(|(name, text)| {
        let file = checkout.join(name);
        fs_err::create_dir_all(file.with_file_name(""))?;
        fs_err::write(file, text.replace("<version>", Version::VERSION))
    })?;
    let definition = evaluated(&Host { root: checkout.join("team"), ..host(&checkout)? })?;

    let edits = [
        (part, Edit::Modified, true),
        (manifest, Edit::Modified, true),
        ("site/index.html", Edit::Modified, runs_a_program),
        ("written.txt", Edit::Modified, runs_a_program),
        ("site/about.html", Edit::Created, tested.is_none() || runs_a_program),
        ("site/index.html", Edit::Removed, tested.is_none() || runs_a_program),
        ("apps/api/server.js", Edit::Created, true),
        ("package-lock.json", Edit::Created, true),
        ("program", Edit::Created, true),
    ];
    let affecting = edits.map(|(path, edit, _)| (path, edit, definition.is_affected_by(&BTreeMap::from([(path.into(), edit)])) == Some(Path::new(path))));
    assert_eq!(affecting, edits, "{:?}", definition.reads().collect_vec());
    let (shared, outside) = (checkout.join("shared.txt"), checkout.join(manifest));
    let watched = [&*shared, Path::new("program"), &*outside].map(|path| definition.reads().find(|read| *read == path));
    assert_eq!(watched, [Some(&*shared), tested.map(Path::new), None], "a manifest above the repository decides nothing");
    Ok(())
}
