#![feature(array_try_map, error_reporter, iterator_try_collect)]

use core::error::Error;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsString;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use clap::Parser as _;
use ignore::WalkBuilder;
use nonempty_collections::NEVec;
use serde::Deserialize;
use serde_json::Value;
use sysexits::ExitCode;
use validated::Validated;
use zirbana_codegen::{App, CodegenError, Description, Need, Setting, csharp, python, rust, typescript};
use zirbana_document::{Document, DocumentError, fixture, given, variable};
use zirbana_types::Key;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, clap::Parser)]
#[command(about = "Writes and checks what the Rust types state: `zirbana.schema.json`, the generated builders, the app files of the fixtures, and \
    each package's version", long_about = None)]
pub enum Command {
    #[command(about = "Writes `zirbana.schema.json`, the source generated from it, and the app files of each fixture's document, and removes \
        each generated file it no longer writes", long_about = None)]
    Write,
    #[command(about = "Fails when a written file is stale or orphaned, or a package's version differs from the workspace's", long_about = None)]
    Check,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const VERSION: &str = env!("CARGO_PKG_VERSION");

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Manifest {
    version: String,
}

#[derive(Deserialize)]
struct Written {
    #[serde(default)]
    apps: Vec<Requests>,
}

#[derive(Deserialize)]
struct Requests {
    #[serde(default)]
    needs: BTreeMap<Key, Value>,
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
    const JAVASCRIPT: &str = "packages/javascript/zirbana";
    const PYTHON: &str = "packages/python/zirbana";
    const DOCUMENTS: [&str; 2] = ["tests/fixtures/portfolio/document.json", "tests/fixtures/app/document.json"];
    let schema = schemars::schema_for!(Document);
    let mut described = serde_json::to_string_pretty(&schema)?;
    described.push('\n');
    let documents = DOCUMENTS.try_map(|document| fs_err::read_to_string(root.join(document)).map(|text| text.replace("<version>", VERSION)))?;
    let packages = match Description::read(schema.as_value()) {
        Ok(description) => [(JAVASCRIPT, typescript::builders::modules(&description)), (PYTHON, python::builders::modules(&description))]
            .map(|(package, modules)| modules.map(|modules| (Path::new(package), modules)).map_err(Unwritten::from))
            .into_iter()
            .collect::<Validated<Vec<_>, _>>(),
        Err(refused) => Validated::fail(Unwritten::from(refused)),
    };
    let decoded = iter::zip(DOCUMENTS.map(Path::new), &documents)
        .map(|(document, text)| {
            let read = zirbana_document::decoded(text.as_bytes()).and_then(|stated| Ok((document, stated, zirbana_types::read::<Written>(text.as_bytes())?)));
            read.map_err(|source| Unwritten::Document { path: document.to_path_buf(), source })
        })
        .collect::<Validated<Vec<_>, _>>();
    let (packages, decoded) = packages.map2(decoded, |built, stated| (built, stated)).ok().map_err(XtaskError::Unwritten)?;
    let apps = decoded.into_iter().flat_map(|(document, stated, Written { apps })| {
        let held = iter::zip(stated.apps, apps);
        held.map(move |(app, requests)| (document, app, requests))
    });
    let records = apps.map(|(document, app, Requests { needs: forms })| {
        let needs = iter::zip(given(&app), forms.into_values()).map(|((key, category, member, variables), form)| {
            let need = Need { category, member, request: fixture(&app, key, form), variable: variable(key), variables };
            (key.clone(), need)
        });
        let settings = app.settings.iter().map(|(key, setting)| {
            let secret = matches!(setting, zirbana_document::Setting::Secret);
            (key.clone(), Setting { variable: variable(key), secret })
        });
        (document, App { name: app.id.name.clone(), needs: needs.collect(), settings: settings.collect() })
    });
    let fixtures = records
        .flat_map(|(document, record)| {
            let project = PathBuf::from(format!("{}.csproj", record.name));
            let spelled = csharp::placed(&project).map(|(_, namespace)| ("Zirbana.g.cs", csharp::written(&record, &namespace)));
            let typed = [("resources.ts", typescript::resources::written(&record)), ("resources.py", python::resources::written(&record))];
            let files = iter::chain(iter::chain(typed, [("backend/mod.rs", rust::written(&record))]), spelled);
            files.map(move |(file, text)| {
                let path = document.with_file_name(file);
                match text {
                    Ok(text) => Ok((path, text)),
                    Err(fmt::Error) => Err(Unwritten::from(CodegenError::Format { file: path })),
                }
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
        .add_custom_ignore_filename(".gitignore")
        .add_custom_ignore_filename(".ignore")
        .filter_entry(move |entry| folders.iter().any(|folder| entry.path().starts_with(folder) || folder.starts_with(entry.path())))
        .build()
        .filter_map(|entry| match &entry {
            Ok(entry) if let Some(source) = entry.error() => Some(Err(source.clone())),
            Ok(entry) if entry.file_type().is_some_and(|kind| !kind.is_dir()) => entry.path().strip_prefix(root).ok().map(|path| Ok(path.to_path_buf())),
            Ok(_) => None,
            Err(source) => Some(Err(source.clone())),
        })
        .try_collect::<BTreeSet<_>>()?;
    let built = packages.into_iter().flat_map(|(package, modules)| modules.into_iter().map(|(path, text)| (package.join(path), text)));
    let generated = iter::chain(built, fixtures);
    let wanted = iter::chain(iter::once((PathBuf::from("zirbana.schema.json"), described)), generated).collect::<BTreeMap<_, _>>();
    walked.retain(|path| !wanted.contains_key(path));
    match command {
        Command::Write => {
            walked.into_iter().map(|path| root.join(path)).try_for_each(fs_err::remove_file)?;
            wanted.into_iter().try_for_each(|(path, text)| {
                let path = root.join(path);
                fs_err::create_dir_all(path.with_file_name("")).and_then(|()| fs_err::write(path, text)).map_err(XtaskError::from)
            })
        }
        Command::Check => {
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
