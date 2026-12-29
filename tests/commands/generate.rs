use core::assert_matches;
use std::{io, process::Command, time::SystemTime};

use rstest::rstest;
use sysexits::ExitCode;
use zirbana_configuration::Written;

use super::{CommandOutput, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

const FILES: [(&str, &str); 3] = [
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

const SHOP: &str = "shop/zirbana/resources.ts";
const API: &str = "api/app_resources/__init__.py";

fn generate(project: &Project) -> io::Result<Written> { CommandOutput::capture(&mut project.engine(&["generate", "--json"]))?.report(ExitCode::Ok) }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn generation_resumes_after_interruption_and_keeps_readers_out_of_git() -> io::Result<()> {
    let project = Project::new(&[&FILES[..], &[("shop/zirbana/..gitignore.a1b2c3", "")]].concat())?;
    let git = |args: &[&str]| Command::new("git").args(args).current_dir(&project.folder).env("GIT_CONFIG_GLOBAL", "/dev/null").output();
    let initialized = git(&["init", "--quiet"])?;
    assert_eq!(ExitCode::try_from(initialized.status), Ok(ExitCode::Ok), "{initialized:?}");
    let root = fs_err::canonicalize(&project.folder)?;
    let written = generate(&project)?;
    assert_eq!(written, Written { files: vec![root.join(SHOP), root.join(API)], ..Written::default() });
    let listed = git(&["ls-files", "--others", "--exclude-standard", "--", "shop/zirbana", "api/app_resources", ".zirbana"])?;
    assert_matches!((ExitCode::try_from(listed.status), listed.stdout.as_slice()), (Ok(ExitCode::Ok), []), "{listed:?}");
    let consumer = "import { resources } from './zirbana/resources.ts'; console.log(JSON.stringify(resources().retries));";
    let retries = 11_u32;
    let read = CommandOutput::capture(Command::new("node").args(["--input-type=module", "--eval", consumer]).current_dir(project.path("shop")).env("ZIRBANA_RETRIES", retries.to_string()))?;
    assert_eq!(read.report::<u32>(ExitCode::Ok)?, retries);
    Ok(())
}

#[test]
fn regeneration_repairs_an_edited_reader_without_reinstating_its_ignore_rule_or_touching_its_peer() -> io::Result<()> {
    let project = Project::new(&FILES)?;
    let written = generate(&project)?;
    let (shop, api) = (project.path(SHOP), project.path(API));
    let rule = shop.with_file_name(".gitignore");
    let current = fs_err::read(&shop)?;
    fs_err::remove_file(&rule)?;
    fs_err::write(&shop, "edited")?;
    fs_err::File::open(&api)?.into_file().set_modified(SystemTime::UNIX_EPOCH)?;
    let before = fs_err::metadata(&api)?.modified()?;
    assert_eq!(generate(&project)?, written);
    assert_eq!((fs_err::exists(&rule)?, fs_err::read(shop)?, fs_err::metadata(api)?.modified()?), (false, current, before));
    Ok(())
}

#[rstest]
#[case::existing_reader(API, "OWNED = 7\n")]
#[case::existing_rules("api/app_resources/.gitignore", "*.tmp\n")]
fn a_conflict_in_the_last_app_preserves_its_files_and_leaves_the_first_app_untouched(#[case] path: &str, #[case] text: &str) -> io::Result<()> {
    let project = Project::new(&[&FILES[..], &[(path, text)]].concat())?;
    let answer = project.engine(&["generate", "--json"]).output()?;
    assert_matches!((ExitCode::try_from(answer.status), answer.stdout.as_slice()), (Ok(ExitCode::DataErr), []), "{answer:?}");
    assert_eq!((fs_err::read(project.path(path))?.as_slice(), fs_err::exists(project.path("shop/zirbana"))?), (text.as_bytes(), false));
    Ok(())
}
