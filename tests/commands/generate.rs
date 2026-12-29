use core::{assert_matches, iter};
use std::{io, process::Command};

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
const API: [&str; 2] = ["api/app_resources/__init__.py", "api/app_resources/connections.py"];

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
    assert_eq!(written, Written { files: iter::chain([SHOP], API).map(|file| root.join(file)).collect(), ..Written::default() });
    let listed = git(&["ls-files", "--others", "--exclude-standard", "--", "shop/zirbana", "api/app_resources", ".zirbana"])?;
    assert_matches!((ExitCode::try_from(listed.status), listed.stdout.as_slice()), (Ok(ExitCode::Ok), []), "{listed:?}");
    let consumer = "import { resources } from './zirbana/resources.ts'; console.log(JSON.stringify(resources().retries));";
    let retries = 11_u32;
    let read = CommandOutput::capture(Command::new("node").args(["--input-type=module", "--eval", consumer]).current_dir(project.path("shop")).env("ZIRBANA_RETRIES", retries.to_string()))?;
    assert_eq!(read.report::<u32>(ExitCode::Ok)?, retries);
    Ok(())
}
