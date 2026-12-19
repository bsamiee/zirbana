use core::num::NonZero;
use core::{fmt, iter};
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::process::Stdio;

use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde::Deserialize;
use serde_path_to_error::Segment;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use zirbana_document::{Document, DocumentError, Environment, LOCAL, Owner, ProcessReference, Refusal, Row, Subject, Thing, Zone, grouped, read};

use crate::{CliError, Found, Operation};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Language {
    TypeScript,
    Python,
}

impl Language {
    pub(crate) const fn file(self) -> &'static str {
        match self {
            Self::TypeScript => "backend.ts",
            Self::Python => "backend.py",
        }
    }

    pub(crate) const fn program(self) -> &'static str {
        match self {
            Self::TypeScript => "node",
            Self::Python => "python3",
        }
    }
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub(crate) enum Output {
    #[display("its document")]
    Document,
    #[display("its map of records' sites")]
    Sites,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(untagged)]
enum Step {
    Index(usize),
    Key(String),
}

pub(crate) struct Written {
    pub(crate) bytes: Vec<u8>,
    sites: BTreeMap<Vec<Step>, (PathBuf, NonZero<u32>)>,
}

#[derive(Debug)]
pub(crate) struct Diagnostic {
    written: Option<(PathBuf, NonZero<u32>)>,
    refusal: Refusal,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        crate::site(self.written.as_ref(), out)?;
        write!(out, ": {}", self.refusal)
    }
}

impl Written {
    pub(crate) fn refused(&self, document: &Document, environment: Option<&Environment>, refusals: NEVec<Refusal>) -> CliError {
        fn records(document: &Document) -> Vec<(Subject, Vec<Step>)> {
            fn listed(path: Vec<Step>, ids: impl Iterator<Item = Subject>) -> impl Iterator<Item = (Subject, Vec<Step>)> {
                ids.enumerate().map(move |(index, id)| {
                    let mut site = path.clone();
                    site.push(Step::Index(index));
                    (id, site)
                })
            }
            let key = |word: &str| Step::Key(word.to_owned());
            let zoned = |path: Vec<Step>, zone: &Option<Zone>| zone.as_ref().map(|zone| (Subject::from(zone.id()), path));
            let apps = document.apps.iter().enumerate().flat_map(|(index, app)| {
                let at = move |group: &str, name: &str| vec![key("apps"), Step::Index(index), key(group), key(name)];
                let keys = app.needs.keys().map(|field| (field, "needs")).chain(app.settings.keys().map(|field| (field, "settings")));
                let owners = keys.map(move |(field, group)| (Subject::Owner(Owner::App { app: app.id.clone(), key: field.clone() }), at(group, field.as_ref())));
                let processes = app.processes.keys().map(move |process| (Subject::Process(ProcessReference { app: app.id.clone(), process: process.clone() }), at("processes", process.as_ref())));
                owners.chain(processes)
            });
            let local = &document.local;
            let environments = document.environments.iter().enumerate().flat_map(move |(index, environment)| {
                let within = move |word: &str| vec![key("environments"), Step::Index(index), key(word)];
                let routes = environment.routes.iter().enumerate();
                let zone = move |route| [within("routes"), vec![Step::Index(route), key("zone")]].concat();
                let routes = routes.filter_map(move |(route, held)| zoned(zone(route), &held.zone));
                iter::once((Subject::from(&environment.id), vec![key("environments"), Step::Index(index)]))
                    .chain(listed(within("machines"), environment.machines.iter().map(|machine| Subject::from(&machine.id))))
                    .chain(listed(within("networks"), environment.networks.iter().map(|network| Subject::Network(network.name.clone()))))
                    .chain(listed(within("instances"), environment.instances.iter().map(|instance| Subject::from(&instance.id))))
                    .chain(listed(within("containers"), environment.containers.iter().map(|container| Subject::from(&container.id))))
                    .chain(listed(within("daemons"), environment.daemons.iter().map(|daemon| Subject::from(&daemon.id))))
                    .chain(zoned(within("zone"), &environment.zone))
                    .chain(routes)
            });
            iter::once((Subject::Local, vec![key(LOCAL)]))
                .chain(listed(vec![key("apps")], document.apps.iter().map(|app| Subject::from(&app.id))))
                .chain(apps)
                .chain(listed(vec![key(LOCAL), key("containers")], local.containers.iter().map(|container| Subject::from(&container.id))))
                .chain(listed(vec![key(LOCAL), key("daemons")], local.daemons.iter().map(|daemon| Subject::from(&daemon.id))))
                .chain(environments)
                .collect()
        }
        fn holder(subject: &Subject) -> Option<Subject> {
            match subject {
                Subject::Local | Subject::Network(_) | Subject::Thing { kind: _, name: _ } => Some(subject.clone()),
                Subject::Zone(zone) | Subject::Row(Row::Route { zone, subdomain: _, path: _ }) => Some(Subject::from(zone)),
                Subject::Owner(Owner::App { app, key: _ })
                | Subject::Variable { app, name: _ }
                | Subject::Process(ProcessReference { app, process: _ })
                | Subject::Row(Row::Place { thing: Thing::Process(ProcessReference { app, process: _ }) } | Row::Override { app }) => Some(Subject::from(app)),
                Subject::Row(Row::Place { thing: Thing::Container(id) }) => Some(Subject::from(id)),
                Subject::Row(Row::Place { thing: Thing::Daemon(id) }) => Some(Subject::from(id)),
                Subject::Row(Row::Place { thing: Thing::Instance(id) }) => Some(Subject::from(id)),
                Subject::Backend
                | Subject::Prefix(_)
                | Subject::Owner(Owner::Backend { name: _ })
                | Subject::Port(_)
                | Subject::Folder(_)
                | Subject::Program(_)
                | Subject::Image(_)
                | Subject::Registry(_)
                | Subject::Secret(_)
                | Subject::Config { project: _, config: _ }
                | Subject::Row(Row::Place { thing: Thing::Part(_) }) => None,
            }
        }
        let index = grouped::<_, _, Vec<_>>(records(document).into_iter().map(|(subject, path)| (subject, [path])));
        let held = |subject: &Subject| index.get(subject).or_else(|| holder(subject).and_then(|holder| index.get(&holder))).map_or_default(Vec::as_slice);
        let stated = environment.map_or(Subject::Local, |named| Subject::from(&named.id));
        let locate = |refusal: &Refusal| {
            let (paths, scope, duplicate) = match refusal {
                Refusal::Duplicate { subject, by } => (held(subject), by.iter().next().filter(|_| by.len() == NonZero::<usize>::MIN), true),
                Refusal::Unresolved { subject, within, .. } => (held(subject), Some(&**within), false),
                Refusal::Unhonored { subject, within, .. } => (held(subject), Some(&**within), false),
                Refusal::Cycle { daemon, within } => (held(&Subject::from(daemon)), Some(&**within), false),
                Refusal::Value { .. } => (&[][..], None, false),
            };
            let prefix = held(scope.unwrap_or(&stated)).first();
            let mut scoped = paths.iter().filter(|path| prefix.is_none_or(|key| path.starts_with(key)));
            let nearest = if duplicate { scoped.next_back().or_else(|| paths.last()) } else { scoped.next().or_else(|| paths.first()) };
            self.site(nearest.or(prefix).map_or_default(Vec::as_slice))
        };
        CliError::Refused(refusals.into_nonempty_iter().map(|refusal| Diagnostic { written: locate(&refusal), refusal }).collect())
    }

    fn site(&self, refused: &[Step]) -> Option<(PathBuf, NonZero<u32>)> {
        iter::successors(Some(refused), |path| path.split_last().map(|(_, parent)| parent)).find_map(|prefix| self.sites.get(prefix).cloned())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn emitted() -> Result<(Written, Document), CliError> {
    const RUN: &str = "zirbana-";
    let (typescript, python) = tokio::join!(fs_err::tokio::try_exists(Language::TypeScript.file()), fs_err::tokio::try_exists(Language::Python.file()));
    let language = match (typescript?, python?) {
        (true, false) => Ok(Language::TypeScript),
        (false, true) => Ok(Language::Python),
        (false, false) => Err(CliError::Definitions { found: Found::Neither }),
        (true, true) => Err(CliError::Definitions { found: Found::Both }),
    }?;
    let (arguments, unset): (&[&str], &[&str]) = match language {
        Language::TypeScript => (&["--input-type=module", "--eval", r#"await import(process.env.ZIRBANA_RUNNER ?? "zirbana/definition")"#], &["NODE_OPTIONS"]),
        Language::Python => (&["-m", "zirbana.definition"], &["PYTHONSAFEPATH", "PYTHONINSPECT"]),
    };
    let readable: io::Result<usize> = try { fs_err::tokio::File::open(language.file()).await?.read(&mut [0]).await? };
    readable.map_err(|source| CliError::Io { operation: Operation::Read, source })?;
    let folder = TempDir::with_prefix(RUN)?;
    unset
        .iter()
        .fold(&mut Command::new(language.program()), |command, variable| command.env_remove(variable))
        .env("ZIRBANA_OUTDIR", folder.path())
        .args(arguments)
        .arg(language.file())
        .stdin(Stdio::null())
        .stdout(io::stderr())
        .kill_on_drop(true)
        .status()
        .await
        .map_err(|source| CliError::Io { operation: Operation::Start(language), source })?
        .exit_ok()
        .map_err(|source| CliError::Failed { language, source })?;
    let unwritten = |output| move |source: io::Error| if source.kind() == ErrorKind::NotFound { CliError::Unwritten { language, output } } else { source.into() };
    let (bytes, map) = tokio::join!(fs_err::tokio::read(folder.path().join("document.json")), fs_err::tokio::read(folder.path().join("written.json")));
    let (bytes, map) = (bytes.map_err(unwritten(Output::Document))?, map.map_err(unwritten(Output::Sites))?);
    let sites = read::<Vec<(Vec<Step>, PathBuf, NonZero<u32>)>>(&map).map_err(|source| CliError::Unmapped { language, source })?;
    let written = Written { bytes, sites: sites.into_iter().map(|(path, file, line)| (path, (file, line))).collect() };
    let decoded = match zirbana_document::decoded(&written.bytes) {
        Ok(document) => Ok(document),
        Err(DocumentError::Shape(error)) => {
            let refused = error
                .path()
                .iter()
                .map_while(|segment| match segment {
                    Segment::Seq { index } => Some(Step::Index(*index)),
                    Segment::Map { key } | Segment::Enum { variant: key } => Some(Step::Key(key.clone())),
                    Segment::Unknown => None,
                })
                .collect::<Vec<_>>();
            Err(CliError::Shaped { written: written.site(&refused), source: error })
        }
        Err(DocumentError::Rules { document, refusals }) => Err(written.refused(&document, None, refusals)),
    }?;
    Ok((written, decoded))
}
