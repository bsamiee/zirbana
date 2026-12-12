#![feature(deref_patterns, error_reporter, iterator_try_collect)]

use core::error::Error;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsString;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf, StripPrefixError};

use clap::Parser as _;
use ignore::WalkBuilder;
use nonempty_collections::NEVec;
use serde::Deserialize;
use sysexits::ExitCode;
use validated::Validated;
use zirbana_codegen::{CodegenError, Description, python, typescript};
use zirbana_document::Document;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, clap::Parser)]
#[command(about = "Writes and checks what the Rust types state: `zirbana.schema.json`, the generated builders, and each package's version", long_about = None)]
pub enum Command {
    #[command(about = "Writes `zirbana.schema.json`, the source generated from it, and the Python package's version, and removes each generated \
        file it no longer writes", long_about = None)]
    Write,
    #[command(about = "Fails when a written file is stale or orphaned, or a package's version differs from the workspace's", long_about = None)]
    Check,
    #[command(about = "Writes each image pin of the engine's crates at the digests its tag holds at each registry it names, refusing a pin whose \
        `linux/amd64` and `linux/arm64` images differ between registries", long_about = None)]
    Bump,
    #[command(about = "Runs the parallel workspace gate tasks", long_about = None)]
    Gate {
        #[arg(long, value_enum)]
        host: Option<Host>,
        #[arg(long, value_delimiter = ',')]
        only: Vec<String>,
        #[arg(long)]
        json_report: Option<PathBuf>,
        #[arg(long, env = "RUSTC_STABLE", hide_env_values = true)]
        rustc_stable: Option<PathBuf>,
        #[arg(long, env = "CLIPPY_DRIVER_STABLE", hide_env_values = true)]
        clippy_driver_stable: Option<PathBuf>,
    },
    #[command(about = "Removes Cargo and TypeScript build outputs", long_about = None)]
    Clean,
    #[command(about = "Installs the pnpm workspace dependencies", long_about = None)]
    JsInstall,
    #[command(about = "Builds the Python wheel via uv", long_about = None)]
    PyBuild,
    #[command(about = "Updates uv.lock for the Python workspace", long_about = None)]
    PyLock,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const VERSION: &str = env!("CARGO_PKG_VERSION");

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Manifest {
    version: String,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Drift {
    #[error("`{path}` states version `{found}`, where the workspace states `{VERSION}`", path = path.display())]
    Version { path: PathBuf, found: String },
    #[error("`{path}` is stale, run `cargo xtask write`", path = path.display())]
    Stale { path: PathBuf },
}

#[derive(Debug, thiserror::Error)]
pub enum XtaskError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("could not walk the generated files")]
    Walk(#[from] ignore::Error),
    #[error("could not write the interface description")]
    Description(#[from] serde_json::Error),
    #[error(fmt = listed)]
    Unwritten(NEVec<CodegenError>),
    #[error("`{path}` is not a manifest with a version", path = path.display())]
    Manifest { path: PathBuf, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(fmt = listed)]
    Drifted(NEVec<Drift>),
    #[error(fmt = listed)]
    Unbumped(NEVec<Unbumped>),
    #[error(fmt = listed)]
    Gate(NEVec<Failure>),
}

impl From<XtaskError> for ExitCode {
    fn from(value: XtaskError) -> Self {
        match value {
            XtaskError::Io(source) => source.into(),
            XtaskError::Walk(source) => source.into_io_error().map_or(Self::Software, Self::from),
            XtaskError::Description(_) | XtaskError::Unwritten(_) | XtaskError::Gate(_) => Self::Software,
            XtaskError::Manifest { path: _, source: _ } | XtaskError::Drifted(_) => Self::DataErr,
            XtaskError::Unbumped(errors) => match errors.first() {
                Unbumped::Source { path: _, source: _ } | Unbumped::Unplatformed { reference: _, platform: _ } | Unbumped::Split { first: _, second: _, platform: _ } => Self::DataErr,
                Unbumped::Started { reference: _, source: _ } | Unbumped::Answered { reference: _, printed: _ } => Self::Unavailable,
                Unbumped::Undecoded { reference: _, source: _ } => Self::Protocol,
            },
        }
    }
}

fn listed<E>(errors: &NEVec<E>, out: &mut fmt::Formatter<'_>) -> fmt::Result
where E: Error {
    let (first, rest) = errors.split_first();
    write!(out, "{}", Report::new(first))?;
    rest.iter().try_for_each(|error| write!(out, "\n{}", Report::new(error)))
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn run(command: Command, root: &Path) -> Result<(), XtaskError> {
    let (mut stdout, mut stderr) = (io::sink(), io::sink());
    run_with(command, root, &mut stdout, &mut stderr)
}

fn run_with<WOut, WErr>(command: Command, root: &Path, stdout: &mut WOut, stderr: &mut WErr) -> Result<(), XtaskError>
where
    WOut: Write,
    WErr: Write,
{
    const JAVASCRIPT: &str = "packages/javascript/zirbana";
    const PYTHON: &str = "packages/python/zirbana";
    const HEADER: &str = "# Generated by `cargo xtask write` from the workspace version of `Cargo.toml`: change that version, never this file.\n\n";
    fn generated(root: &Path) -> Result<(BTreeMap<PathBuf, String>, BTreeSet<PathBuf>), XtaskError> {
        let schema = schemars::schema_for!(Document);
        let mut described = serde_json::to_string_pretty(&schema)?;
        described.push('\n');
        let packages = match Description::read(schema.as_value()) {
            Ok(description) => [(JAVASCRIPT, typescript::modules(&description)), (PYTHON, python::modules(&description))]
                .into_iter()
                .map(|(package, modules)| modules.map_or_else(Validated::Fail, |modules| Validated::Good((Path::new(package), modules))))
                .collect::<Validated<Vec<_>, _>>(),
            Err(refused) => Validated::Fail(refused),
        };
        let packages = packages.ok().map_err(XtaskError::Unwritten)?;
        let folders = packages
            .iter()
            .filter_map(|(package, modules)| {
                let parents = modules.iter().filter_map(|(path, _)| path.parent());
                parents.reduce(|left, right| left.ancestors().find(|ancestor| right.starts_with(ancestor)).unwrap_or(left)).map(|folder| root.join(package).join(folder))
            })
            .collect::<Vec<_>>();
        let mut walked = WalkBuilder::new(root)
            .standard_filters(false)
            .ignore(true)
            .git_ignore(true)
            .require_git(false)
            .filter_entry(move |entry| folders.iter().any(|folder| entry.path().starts_with(folder) || folder.starts_with(entry.path())))
            .build()
            .filter_map(|entry| match &entry {
                Ok(entry) if let Some(source) = entry.error() => Some(Err(source.clone())),
                Ok(entry) if entry.file_type().is_some_and(|kind| !kind.is_dir()) => match entry.path().strip_prefix(root) {
                    Ok(path) => Some(Ok(path.to_path_buf())),
                    Err(StripPrefixError { .. }) => None,
                },
                Ok(_) => None,
                Err(source) => Some(Err(source.clone())),
            })
            .try_collect::<BTreeSet<_>>()?;
        let built = packages.into_iter().flat_map(|(package, modules)| modules.into_iter().map(|(path, text)| (package.join(path), text)));
        let module = format!("{HEADER}__all__ = [\"version\"]\n\nversion = \"{VERSION}\"\n");
        let produced = [(PathBuf::from("zirbana.schema.json"), described), (Path::new(PYTHON).join("python/zirbana/_generated/_version.py"), module)];
        let wanted = iter::chain(produced, built).collect::<BTreeMap<_, _>>();
        walked.retain(|path| !wanted.contains_key(path));
        Ok((wanted, walked))
    }

    match command {
        Command::Write => {
            let (wanted, walked) = generated(root)?;
            walked.into_iter().map(|path| root.join(path)).try_for_each(fs_err::remove_file)?;
            wanted.into_iter().try_for_each(|(path, text)| {
                let path = root.join(path);
                fs_err::create_dir_all(path.with_file_name("")).and_then(|()| fs_err::write(path, text)).map_err(XtaskError::from)
            })
        }
        Command::Check => {
            let (wanted, walked) = generated(root)?;
            let manifest = Path::new(JAVASCRIPT).join("package.json");
            let stated = fs_err::read(root.join(&manifest))?;
            let Manifest { version } = zirbana_document::read(&stated).map_err(|source| XtaskError::Manifest { path: manifest.clone(), source })?;
            let versioned = (version != VERSION).then_some(Ok(Drift::Version { path: manifest, found: version }));
            let compared = wanted.into_iter().filter_map(|(path, text)| match fs_err::read(root.join(&path)) {
                Ok(found) => (found != text.as_bytes()).then_some(Ok(Drift::Stale { path })),
                Err(source) if source.kind() == ErrorKind::NotFound => Some(Ok(Drift::Stale { path })),
                Err(source) => Some(Err(source)),
            });
            let orphaned = walked.into_iter().map(|path| Ok(Drift::Stale { path }));
            let drifts = iter::chain(versioned, iter::chain(compared, orphaned)).try_collect::<Vec<_>>()?;
            NEVec::try_from_vec(drifts).map_or(Ok(()), |drifts| Err(XtaskError::Drifted(drifts)))
        }
        Command::Bump => bump::bumped(root),
        Command::Gate { host, only, json_report, rustc_stable, clippy_driver_stable } => {
            let toolchain = gate::Toolchain { rustc: rustc_stable, clippy_driver: clippy_driver_stable };
            gate::run_gate(host, &only, json_report.as_deref(), &toolchain, root, stdout, stderr)
        }
        Command::Clean => gate::run_utility("clean", &[("cargo", &["clean"]), ("pnpm", &["exec", "tsc", "--build", "--clean", "tests/fixtures"])], root, stdout, stderr),
        Command::JsInstall => gate::run_utility("js-install", &[("pnpm", &["install"])], root, stdout, stderr),
        Command::PyBuild => gate::run_utility("py-build", &[("uv", &["build", "--wheel", "--package", "zirbana"])], root, stdout, stderr),
        Command::PyLock => gate::run_utility("py-lock", &[("uv", &["lock"])], root, stdout, stderr),
    }
}

pub fn execute(arguments: impl IntoIterator<Item: Into<OsString> + Clone>, root: &Path, mut stdout: impl Write, mut stderr: impl Write) -> ExitCode {
    let status = match Command::try_parse_from(arguments).map(|command| run_with(command, root, &mut stdout, &mut stderr)) {
        Ok(Ok(())) => Ok(ExitCode::Ok),
        Ok(Err(error)) => writeln!(stderr, "error: {}", Report::new(&error)).map(|()| error.into()),
        Err(refused) if refused.use_stderr() => write!(stderr, "{}", refused.render()).map(|()| ExitCode::Usage),
        Err(help) => write!(stdout, "{}", help.render()).or_else(|source| (source.kind() == ErrorKind::BrokenPipe).ok_or(source)).map(|()| ExitCode::Ok),
    };
    status.unwrap_or_else(ExitCode::from)
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod bump;
mod gate;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use bump::{Platform, Unbumped};
pub use gate::{Failure, Host};
