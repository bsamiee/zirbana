use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;
use zirbana::decoding::read;
use zirbana_bindings::Language;
use zirbana_project_tests::packages::nuget_config;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");

pub(crate) const SCRATCH: &str = env!("CARGO_TARGET_TMPDIR");

pub(crate) const PYTHON_PACKAGES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../sdks/python/zirbana/python");

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) type Failure = Box<dyn core::error::Error>;

pub(crate) struct Evaluation {
    pub(crate) document: Value,
    pub(crate) sites: BTreeMap<String, (String, usize)>,
}

impl Evaluation {
    pub(crate) fn of(language: Language, folder: &Path, stem: &str) -> Result<Self, Failure> {
        const EVALUATOR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../sdks/typescript/zirbana/evaluation.ts");
        let (written, file) = (TempDir::new_in(SCRATCH)?, filename(language, stem));
        let (output, file) = (written.path().as_os_str(), OsStr::new(&file));
        let program: &[&OsStr] = match language {
            Language::TypeScript => &[OsStr::new(EVALUATOR), output, file],
            Language::Python => &[OsStr::new("-m"), OsStr::new("zirbana.evaluation"), output, file],
            Language::CSharp | Language::Rust => &[file, output],
        };
        run(language, folder, program)?;
        let place = |steps: Vec<Value>| steps.iter().fold(String::new(), |above, step| format!("{above}/{}", step.as_str().map_or_else(|| step.to_string(), str::to_owned)));
        let positions = read::<Vec<(Vec<Value>, String, usize)>>(&fs_err::read(written.path().join("positions.json"))?)?;
        let sites = positions.into_iter().map(|(steps, file, line)| (place(steps), (file, line))).collect();
        Ok(Self { document: read(&fs_err::read(written.path().join("document.json"))?)?, sites })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn filename(language: Language, stem: &str) -> String {
    let extension = match language {
        Language::TypeScript => "ts",
        Language::Python => "py",
        Language::CSharp => "cs",
        Language::Rust => "rs",
    };
    format!("{stem}.{extension}")
}

pub(crate) fn run(language: Language, folder: &Path, program: &[&OsStr]) -> Result<String, Failure> {
    let output = match language {
        Language::TypeScript => Command::new("node").args(program).current_dir(folder).output()?,
        Language::Python => Command::new("python3").arg("-B").args(program).env("PYTHONPATH", format!("python:{PYTHON_PACKAGES}")).current_dir(folder).output()?,
        Language::CSharp => {
            let (file, arguments) = program.split_first().ok_or("a program has a file")?;
            dotnet(folder, &[&["run", "--no-launch-profile", "--file"].map(OsStr::new)[..], &[file, OsStr::new("--")], arguments].concat())?
        }
        Language::Rust => cargo(folder, program)?,
    };
    Ok(output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned()).ok_or_else(|| printed(&output))?)
}

pub(crate) fn dotnet(folder: &Path, arguments: &[&OsStr]) -> Result<Output, Failure> {
    let project = TempDir::new_in(SCRATCH)?;
    let sources = fs_err::read_dir(folder)?.collect::<Result<Vec<_>, _>>()?.into_iter().filter(|entry| entry.path().extension().is_some_and(|extension| extension == "cs"));
    sources.map(|entry| fs_err::copy(entry.path(), project.path().join(entry.file_name()))).collect::<Result<Vec<_>, _>>()?;
    fs_err::write(project.path().join("NuGet.Config"), nuget_config(Path::new(SCRATCH))?)?;
    let settings = ["--property:PublishAot=false", "--property:DeterministicSourcePaths=false"];
    let (command, rest) = arguments.split_first().ok_or("`dotnet` takes a command")?;
    Ok(Command::new("dotnet").arg(command).args(settings).args(rest).current_dir(project.path()).output()?)
}

pub(crate) fn cargo(folder: &Path, arguments: &[&OsStr]) -> Result<Output, Failure> {
    let target = TempDir::new_in(SCRATCH)?;
    let lockfile = target.path().join("Cargo.lock");
    fs_err::copy(Path::new(ROOT).join("Cargo.lock"), &lockfile)?;
    let command = [("CARGO_BUILD_BUILD_DIR", target.path().join("build")), ("CARGO_TARGET_DIR", target.path().join("target")), ("CARGO_RESOLVER_LOCKFILE_PATH", lockfile)];
    Ok(Command::new("cargo").arg("-Zscript").args(arguments).current_dir(folder).envs(command).env("CARGO_BUILD_WARNINGS", "warn").output()?)
}

pub(crate) fn printed(output: &Output) -> String { [&output.stdout, &output.stderr].map(|bytes| String::from_utf8_lossy(bytes).into_owned()).concat() }
