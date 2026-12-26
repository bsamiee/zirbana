use std::{collections::BTreeSet, io, path::PathBuf, process::Command};

use rstest::rstest;

use super::{CommandOutput, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

const APPS: &str = r#"export default { schema: "<version>", backend: "tools", apps: [
    { id: "app:shop", source: { node: { path: "./shop" } }, settings: { greeting: "hello" } },
    { id: "app:api", source: { python: { path: "./api" } } },
    { id: "app:tiler", source: { rust: { path: "./tiler" } } },
] };"#;

const FILES: [(&str, &str); 7] = [
    ("backend.ts", APPS),
    ("shop/package.json", r#"{ "type": "module" }"#),
    ("shop/read.ts", "import { resources } from './zirbana/resources.ts'; console.log(resources({ ZIRBANA_GREETING: 'hi' }).greeting);"),
    ("api/pyproject.toml", "[project]\nname = \"api\"\nversion = \"1\"\n[build-system]\nbuild-backend = \"uv_build\"\n"),
    ("api/src/api/__init__.py", ""),
    ("tiler/Cargo.toml", "[workspace]\n[package]\nname = \"tiler\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
    ("tiler/src/main.rs", "mod resources;\nfn main() {}\n"),
];

fn tracked(project: &Project) -> io::Result<BTreeSet<PathBuf>> {
    let git = |arguments: &[&str]| Command::new("git").args(arguments).current_dir(&project.folder).env("GIT_CONFIG_GLOBAL", "/dev/null").output();
    git(&["init", "--quiet"])?;
    let listed = CommandOutput::from(git(&["ls-files", "--others", "--exclude-standard"])?);
    Ok(listed.stdout.lines().map(PathBuf::from).collect())
}

fn generate(project: &Project) -> io::Result<Vec<PathBuf>> {
    let answer = CommandOutput::capture(&mut project.engine(&["generate"]))?;
    if answer.status != Some(0) {
        return Err(io::Error::other(answer.stderr));
    }
    let root = fs_err::canonicalize(&project.folder)?;
    Ok(answer.stdout.lines().map(|line| root.join(line)).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn every_app_reads_its_generated_file_which_git_never_sees() -> io::Result<()> {
    let project = Project::new(&FILES)?;
    let before = tracked(&project)?;
    let written = generate(&project)?;
    let files = written.iter().map(|path| fs_err::metadata(path).map(|found| found.is_file())).collect::<io::Result<Vec<_>>>()?;
    assert_eq!((files, tracked(&project)?), (vec![true; 3], before), "{written:?}");
    let read = CommandOutput::from(Command::new("node").arg("read.ts").current_dir(project.path("shop")).output()?);
    assert_eq!((read.status, read.stdout.as_str()), (Some(0), "hi\n"), "{}", read.stderr);
    Ok(())
}

#[test]
fn generating_again_touches_only_a_file_that_changed() -> io::Result<()> {
    let project = Project::new(&FILES)?;
    let written = generate(&project)?;
    let seen = || written.iter().map(|path| Ok((fs_err::read(path)?, fs_err::metadata(path)?.modified()?))).collect::<io::Result<Vec<_>>>();
    let before = seen()?;
    assert_eq!((generate(&project)?, seen()?), (written.clone(), before.clone()));
    let [edited, ..] = written.as_slice() else { return Err(io::ErrorKind::NotFound.into()) };
    fs_err::write(edited, "edited\n")?;
    generate(&project)?;
    let contents = |held: Vec<(Vec<u8>, _)>| held.into_iter().map(|(bytes, _)| bytes).collect::<Vec<_>>();
    assert_eq!(contents(seen()?), contents(before));
    Ok(())
}

#[rstest]
#[case::file_of_the_team("api/src/api/app_resources/__init__.py", "OWNED = 7\n")]
#[case::folder_with_other_rules("shop/zirbana/.gitignore", "*.tmp\n")]
#[case::module_of_the_team("tiler/src/resources.rs", "pub const OWNED: u32 = 7;\n")]
fn a_file_the_team_owns_stops_generation_before_anything_is_written(#[case] path: &str, #[case] text: &str) -> io::Result<()> {
    let project = Project::new(&[&FILES[..], &[(path, text)]].concat())?;
    let before = tracked(&project)?;
    let answer = CommandOutput::capture(&mut project.engine(&["generate"]))?;
    assert_eq!((answer.status, answer.stdout.as_str(), tracked(&project)?, fs_err::read_to_string(project.path(path))?), (Some(65), "", before, text.to_owned()), "{}", answer.stderr);
    Ok(())
}

#[test]
fn a_wrong_path_of_one_app_is_named_before_anything_is_written() -> io::Result<()> {
    let project = Project::new(&FILES)?;
    fs_err::write(project.path("backend.ts"), fs_err::read_to_string(project.path("backend.ts"))?.replace("./shop", "./shpo"))?;
    let before = tracked(&project)?;
    let answer = CommandOutput::capture(&mut project.engine(&["generate"]))?;
    assert_eq!((answer.status, answer.stdout.as_str(), answer.stderr.contains("`shpo`"), tracked(&project)?), (Some(65), "", true, before), "{}", answer.stderr);
    Ok(())
}

#[test]
fn a_file_an_interrupted_run_or_a_colleague_left_is_brought_up_to_date() -> io::Result<()> {
    let project = Project::new(&[&FILES[..], &[("shop/zirbana/..gitignore.a1b2c3", "")]].concat())?;
    let before = tracked(&project)?;
    let written = generate(&project)?;
    assert_eq!(tracked(&project)?.difference(&before).count(), 0, "a staged file of a stopped run is no file of the team");
    let (rule, file) = (project.path("shop/zirbana/.gitignore"), project.path("shop/zirbana/resources.ts"));
    fs_err::remove_file(&rule)?;
    let current = fs_err::read_to_string(&file)?;
    fs_err::write(&file, current.replace("GREETING", "FORMER"))?;
    assert_eq!((generate(&project)?, fs_err::exists(&rule)?, fs_err::read_to_string(&file)?), (written, false, current), "a file checked in without the rule follows the definition");
    Ok(())
}
