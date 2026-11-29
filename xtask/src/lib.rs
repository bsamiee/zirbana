#![feature(error_reporter, iterator_try_collect)]

use core::error::Error;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsString;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf, StripPrefixError};

use clap::Parser as _;
use ignore::WalkBuilder;
use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _};
use serde::Deserialize;
use sysexits::ExitCode;
use validated::Validated;
use zirbana_codegen::{CodegenError, Description, csharp, python, rust, typescript};
use zirbana_document::{App, Document, DocumentError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, clap::Parser)]
#[command(about = "Writes and checks what the Rust types state: `zirbana.schema.json`, the generated builders, the app files of the fixtures, and \
    each package's version", long_about = None)]
pub enum Command {
    #[command(about = "Writes `zirbana.schema.json`, the source generated from it, the Python package's version, and the app files of each \
        fixture's document, and removes each generated file it no longer writes", long_about = None)]
    Write,
    #[command(about = "Fails when a written file is stale or orphaned, or a package's version differs from the workspace's", long_about = None)]
    Check,
    #[command(about = "Writes each image pin of the engine's crates at the digests its tag holds at each registry it names, refusing a pin whose \
        `linux/amd64` and `linux/arm64` images differ between registries", long_about = None)]
    Bump,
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
pub enum Unwritten {
    #[error(transparent)]
    Generated(#[from] CodegenError),
    #[error("`{path}` is no document the engine reads", path = path.display())]
    Document { path: PathBuf, source: DocumentError },
}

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
    Unwritten(NEVec<Unwritten>),
    #[error("`{path}` is not a manifest with a version", path = path.display())]
    Manifest { path: PathBuf, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(fmt = listed)]
    Drifted(NEVec<Drift>),
    #[error(fmt = listed)]
    Unbumped(NEVec<Unbumped>),
}

impl From<XtaskError> for ExitCode {
    fn from(value: XtaskError) -> Self {
        match value {
            XtaskError::Io(source) => source.into(),
            XtaskError::Walk(source) => source.into_io_error().map_or(Self::Software, Self::from),
            XtaskError::Unwritten(errors) => match errors.first() {
                Unwritten::Generated(_) => Self::Software,
                Unwritten::Document { path: _, source: _ } => Self::DataErr,
            },
            XtaskError::Description(_) => Self::Software,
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

fn written(app: &App) -> impl Iterator<Item = (PathBuf, Result<String, fmt::Error>)> {
    let typed = [(PathBuf::from("resources.ts"), typescript::resources::written(app)), (PathBuf::from("resources.py"), python::resources::written(app))];
    let crated = (Path::new(rust::MODULE).join("mod.rs"), rust::written(app));
    let spelled = (PathBuf::from("Zirbana.g.cs"), csharp::written(app, &csharp::namespace(app.id.name().as_ref())));
    iter::chain(typed, [crated, spelled])
}

pub fn run(command: Command, root: &Path) -> Result<(), XtaskError> {
    const JAVASCRIPT: &str = "packages/javascript/zirbana";
    const PYTHON: &str = "packages/python/zirbana";
    const DEFINITIONS: &str = "tests/fixtures/definitions";
    const RESOURCES: &str = "tests/fixtures/resources";
    const HEADER: &str = "# Generated by `cargo xtask write` from the workspace version of `Cargo.toml`: change that version, never this file.\n\n";
    fn generated(root: &Path) -> Result<(BTreeMap<PathBuf, String>, BTreeSet<PathBuf>), XtaskError> {
        fn failed<T>(refused: NEVec<CodegenError>) -> Validated<T, Unwritten> { Validated::Fail(refused.into_nonempty_iter().map(Unwritten::from).collect()) }

        let schema = schemars::schema_for!(Document);
        let mut described = serde_json::to_string_pretty(&schema)?;
        described.push('\n');
        let entries = fs_err::read_dir(root.join(DEFINITIONS))?.map(|entry| entry.and_then(|entry| Ok((entry.file_type()?, entry.file_name()))));
        let mut cases = entries.filter_map(|entry| match entry {
            Ok((kind, case)) => kind.is_dir().then_some(Ok(case)),
            Err(unread) => Some(Err(unread)),
        });
        let documents = cases.try_collect::<BTreeSet<_>>()?.into_iter().map(|case| {
            let document = Path::new(DEFINITIONS).join(&case).join("document.json");
            fs_err::read_to_string(root.join(&document)).map(|text| (case, document, text.replace("<version>", VERSION)))
        });
        let documents = documents.collect::<io::Result<Vec<_>>>()?;
        let packages = match Description::read(schema.as_value()) {
            Ok(description) => [(JAVASCRIPT, typescript::builders::modules(&description)), (PYTHON, python::builders::modules(&description))]
                .into_iter()
                .map(|(package, modules)| modules.map_or_else(failed, |modules| Validated::Good((Path::new(package), modules))))
                .collect::<Validated<Vec<_>, _>>(),
            Err(refused) => failed(refused),
        };
        let decoded = documents
            .into_iter()
            .map(|(case, document, text)| match zirbana_document::decoded(text.as_bytes()) {
                Ok(stated) => Ok((case, stated)),
                Err(source) => Err(Unwritten::Document { path: document, source }),
            })
            .collect::<Validated<Vec<_>, _>>();
        let (packages, decoded) = packages.map2(decoded, |built, stated| (built, stated)).ok().map_err(XtaskError::Unwritten)?;
        let apps = decoded.iter().flat_map(|(case, stated)| stated.apps.iter().map(move |app| (Path::new(RESOURCES).join(case).join(app.id.name().as_ref()), app)));
        let fixtures = apps
            .flat_map(|(folder, app)| {
                written(app).map(move |(file, text)| {
                    let path = folder.join(file);
                    text.map_err(|fmt::Error| Unwritten::from(CodegenError::Format { file: path.clone() })).map(|text| (path, text))
                })
            })
            .collect::<Validated<Vec<_>, _>>()
            .ok()
            .map_err(XtaskError::Unwritten)?;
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
        let generated = iter::chain(built, fixtures);
        let module = format!("{HEADER}__all__ = [\"version\"]\n\nversion = \"{VERSION}\"\n");
        let produced = [(PathBuf::from("zirbana.schema.json"), described), (Path::new(PYTHON).join("python/zirbana/_generated/_version.py"), module)];
        let wanted = iter::chain(produced, generated).collect::<BTreeMap<_, _>>();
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
            let Manifest { version } = zirbana_types::read(&stated).map_err(|source| XtaskError::Manifest { path: manifest.clone(), source })?;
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
    }
}

pub fn execute(arguments: impl IntoIterator<Item: Into<OsString> + Clone>, root: &Path, mut stdout: impl Write, mut stderr: impl Write) -> ExitCode {
    let status = match Command::try_parse_from(arguments).map(|command| run(command, root)) {
        Ok(Ok(())) => Ok(ExitCode::Ok),
        Ok(Err(error)) => writeln!(stderr, "error: {}", Report::new(&error)).map(|()| error.into()),
        Err(refused) if refused.use_stderr() => write!(stderr, "{}", refused.render()).map(|()| ExitCode::Usage),
        Err(help) => write!(stdout, "{}", help.render()).or_else(|source| (source.kind() == ErrorKind::BrokenPipe).ok_or(source)).map(|()| ExitCode::Ok),
    };
    status.unwrap_or_else(ExitCode::from)
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod bump;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use bump::{Platform, Unbumped};
