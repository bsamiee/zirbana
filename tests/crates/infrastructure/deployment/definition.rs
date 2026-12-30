use core::future::ready;
use core::time::Duration;
use core::{error::Error, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;
use std::{env, io};

use itertools::Itertools;
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::time::sleep;
use zirbana::environment::Environment;
use zirbana::project::Version;
use zirbana_build::Edit;
use zirbana_deployment::definition::Definition;
use zirbana_deployment::definition::disclosure::Withheld;
use zirbana_deployment::host::{Host, Run};
use zirbana_filesystem::locks::{Access, LockFile};

use crate::environments::{host, runtime};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn evaluated(host: &Host) -> Result<Definition, Box<dyn Error>> { evaluated_during(host, ready(Ok(()))) }

fn evaluated_during(host: &Host, work: impl Future<Output = io::Result<()>>) -> Result<Definition, Box<dyn Error>> {
    const SDKS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../sdks");
    let evaluators = [("ZIRBANA_EVALUATOR", "typescript/zirbana/evaluation.ts"), ("PYTHONPATH", "python/zirbana/python")].map(|(name, path)| (name, Some(format!("{SDKS}/{path}"))));
    let run = Run::new("config", host.started);
    let (definition, worked) = temp_env::with_vars(evaluators, || Ok::<_, io::Error>(runtime()?.block_on(async { tokio::join!(Definition::load(&run, host), work) })))?;
    worked?;
    Ok(definition?)
}

fn evaluated_during_install(host: &Host, lock: &Path, (package, installed): (&Path, &str)) -> Result<Definition, Box<dyn Error>> {
    const INSTALL: Duration = Duration::from_millis(500);
    let lock = LockFile::existing(lock).lock(Access::Exclusive)?;
    evaluated_during(host, async {
        sleep(INSTALL).await;
        fs_err::write(package, installed)?;
        drop(lock);
        Ok(())
    })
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

#[rstest]
#[case::npm("package-lock.json", &["node_modules/.modules.yaml", "node_modules/.package-lock.json"])]
#[case::bun("bun.lock", &["node_modules", "node_modules/.bun", "node_modules/.modules.yaml", "node_modules/.package-lock.json", "team/node_modules"])]
fn a_definition_of_a_workspace_reads_what_an_install_changes_last(#[case] lockfile: &str, #[case] changed: &[&str]) -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let checkout = fs_err::canonicalize(folder.path())?;
    let team = checkout.join("team");
    fs_err::create_dir(&team)?;
    let backend = format!(r#"export default {{ schema: "{}", backend: "tools" }};"#, Version::VERSION);
    [(".git", ""), (lockfile, "{}"), ("team/backend.ts", backend.as_str())].into_iter().try_for_each(|(name, text)| fs_err::write(checkout.join(name), text))?;
    let definition = evaluated(&Host { root: team.clone(), ..host(&checkout)? })?;
    let reads = definition.reads().map(|read| team.join(read)).collect::<BTreeSet<_>>();
    let states = ["node_modules", "node_modules/.bun", "node_modules/.modules.yaml", "node_modules/.package-lock.json", "team/node_modules"];
    assert_eq!(states.into_iter().filter(|state| reads.contains(&checkout.join(state))).collect_vec(), changed, "{reads:?}");
    Ok(())
}

#[test]
fn a_definition_loads_the_packages_that_uv_is_installing() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let checkout = fs_err::canonicalize(folder.path())?;
    let environment = checkout.join(".venv");
    let created = Command::new("python3").args(["-m", "venv", "--without-pip"]).arg(&environment).status()?;
    assert!(created.success(), "{created}");
    let library = fs_err::read_dir(environment.join("lib"))?.exactly_one().map_err(|_| "the environment holds the packages of one Python")??;
    let packages = library.path().join("site-packages");
    fs_err::write(packages.join("part.py"), "name = 'former'\n")?;
    fs_err::write(environment.join(".lock"), "")?;
    fs_err::write(checkout.join("backend.py"), "from part import name\nfrom zirbana import backend\nproject = backend(name)\n")?;
    let path = env::join_paths(iter::chain([environment.join("bin")], env::split_paths(&env::var_os("PATH").unwrap_or_default())))?;
    let host = Host { path, ..host(&checkout)? };
    let definition = evaluated_during_install(&host, &environment.join(".lock"), (&packages.join("part.py"), "name = 'installed'\n"))?;
    assert_eq!(definition.document().backend.to_string(), "installed");
    let relative = packages.strip_prefix(&checkout)?;
    assert_eq!(definition.reads().find(|read| *read == relative), Some(relative), "{:?}", definition.reads().collect_vec());
    Ok(())
}

#[test]
fn a_definition_loads_the_packages_that_bun_is_linking() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let checkout = fs_err::canonicalize(folder.path())?;
    let (packages, backend) = (checkout.join("node_modules"), format!(r#"import {{ name }} from "part"; export default {{ schema: "{}", backend: name }};"#, Version::VERSION));
    fs_err::create_dir_all(packages.join("part"))?;
    fs_err::write(packages.join("part/package.json"), r#"{ "name": "part", "type": "module", "exports": "./index.js" }"#)?;
    fs_err::write(packages.join("part/index.js"), "export const name = 'former';")?;
    fs_err::write(checkout.join("backend.ts"), backend)?;
    let definition = evaluated_during_install(&host(&checkout)?, &packages, (&packages.join("part/index.js"), "export const name = 'installed';"))?;
    assert_eq!(definition.document().backend.to_string(), "installed");
    Ok(())
}

#[rstest]
#[case::of_a_variable(
    |text: &str| json!({ "id": "container:search", "image": "busybox:1.37.0", "env": { "PLAIN": text, "NESTED": { "json": { "value": { "object": { "token": text } } } } } }),
    "containers",
    ["hush", "<withheld>"],
)]
#[case::of_a_file_on_a_host(
    |text: &str| json!({ "id": "machine:web", "capacity": { "ssh": { "host": "web.internal" } }, "upkeep": { "files": { "/etc/shop.conf": { "content": text } } } }),
    "machines",
    ["hush", "<withheld>"],
)]
#[case::in_a_url(
    |text: &str| json!({ "name": "team", "transport": { "alertWebhook": { "endpoint": text } } }),
    "receivers",
    ["https://trial:hush@alerts.example.com/shop?token=hush", "https://alerts.example.com/shop?token=withheld"],
)]
#[case::in_the_address_of_a_database(
    |text: &str| json!({ "id": "cluster:main", "distribution": { "k3s": { "version": "v1.37.4+k3s1", "servers": ["machine:web"], "settings": { "datastore-endpoint": text } } } }),
    "clusters",
    ["postgres://trial:hush@db.internal/k3s", "postgres://db.internal/k3s"],
)]
fn a_declaration_in_a_report_withholds_the_text(#[case] declared: fn(&str) -> Value, #[case] field: &str, #[case] texts: [&str; 2]) -> Result<(), Box<dyn Error>> {
    let [stated, shown] = texts;
    let environment = |text| serde_path_to_error::deserialize::<_, Environment>(json!({ "id": "environment:production", (field): [declared(text)] }));
    assert_eq!(json!(Withheld::from(environment(stated)?)), json!(environment(shown)?));
    Ok(())
}
