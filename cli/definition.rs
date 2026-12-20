use core::mem::DropGuard;
use core::num::NonZero;
use core::{fmt, iter};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use rustix::process::{Pid, Signal, kill_process_group};
use serde::Deserialize;
use serde_path_to_error::Segment;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use zirbana_document::definition::Document;
use zirbana_document::dns::Zone;
use zirbana_document::environment::{Environment, answered};
use zirbana_document::error::{DocumentError, Refusal, Row, Subject, grouped};
use zirbana_document::identity::{Kind, LOCAL, Owner, ProcessReference, Thing};
use zirbana_document::wire::read;

use crate::error::{CliError, Found, Operation};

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
        crate::error::site(self.written.as_ref(), out)?;
        write!(out, ": {}", self.refusal)
    }
}

impl Written {
    pub(crate) fn refused(&self, document: &Document, environment: Option<&Environment>, refusals: NEVec<Refusal>) -> CliError {
        fn records(document: &Document) -> impl Iterator<Item = (Subject, Vec<Step>)> {
            fn listed(path: Vec<Step>, ids: impl Iterator<Item = Subject>) -> impl Iterator<Item = (Subject, Vec<Step>)> {
                ids.enumerate().map(move |(index, id)| {
                    let mut site = path.clone();
                    site.push(Step::Index(index));
                    (id, site)
                })
            }
            let key = |word: &str| Step::Key(word.to_owned());
            let zoned = |path: Vec<Step>, zone: &Option<Zone>| zone.as_ref().map(|zone| (Subject::from(zone.id()), path));
            let apps = document.apps.iter().enumerate().flat_map(move |(index, app)| {
                let at = move |group: &str, name: &str| vec![key("apps"), Step::Index(index), key(group), key(name)];
                let keys = app.needs.keys().map(|field| (field, "needs")).chain(app.settings.keys().map(|field| (field, "settings")));
                let owners = keys.map(move |(field, group)| (Subject::Owner(Owner::App { app: app.id.clone(), key: field.clone() }), at(group, field.as_ref())));
                let processes = app.processes.keys().map(move |process| (Subject::Process(ProcessReference { app: app.id.clone(), process: process.clone() }), at("processes", process.as_ref())));
                owners.chain(processes)
            });
            let local = &document.local;
            let environments = document.environments.iter().enumerate().flat_map(move |(index, environment)| {
                let within = move |word: &str| vec![key("environments"), Step::Index(index), key(word)];
                let routes = environment.routes.iter().enumerate().flat_map(move |(index, route)| {
                    let path = [within("routes"), vec![Step::Index(index)]].concat();
                    let zone = zoned([path.clone(), vec![key("zone")]].concat(), &route.zone);
                    let row = answered(environment, route).ok().flatten().map(|(zone, subdomain)| {
                        let path = route.path.clone().filter(|path| path.as_ref() != "/");
                        Subject::from(Row::Route { zone, subdomain, path })
                    });
                    zone.into_iter().chain(row.map(|row| (row, path)))
                });
                iter::once((Subject::from(&environment.id), vec![key("environments"), Step::Index(index)]))
                    .chain(listed(within("machines"), environment.machines.iter().map(|machine| Subject::from(&machine.id))))
                    .chain(listed(within("machineAssets"), environment.machine_assets.0.iter().map(|asset| Subject::MachineAsset(asset.key()))))
                    .chain(listed(within("networks"), environment.networks.iter().map(|network| Subject::Network(network.name.clone()))))
                    .chain(listed(within("instances"), environment.instances.iter().map(|instance| Subject::from(&instance.id))))
                    .chain(listed(within("containers"), environment.containers.iter().map(|container| Subject::from(&container.id))))
                    .chain(listed(within("daemons"), environment.daemons.iter().map(|daemon| Subject::from(&daemon.id))))
                    .chain(listed(within("place"), environment.place.iter().map(|place| Row::Place { thing: place.thing.clone() }.into())))
                    .chain(listed(within("settings"), environment.settings.iter().map(|settings| Row::Override { app: settings.app.clone() }.into())))
                    .chain(zoned(within("zone"), &environment.zone))
                    .chain(routes)
            });
            iter::once((Subject::Local, vec![key(LOCAL)]))
                .chain(listed(vec![key("apps")], document.apps.iter().map(|app| Subject::from(&app.id))))
                .chain(apps)
                .chain(listed(vec![key(LOCAL), key("containers")], local.containers.iter().map(|container| Subject::from(&container.id))))
                .chain(listed(vec![key(LOCAL), key("daemons")], local.daemons.iter().map(|daemon| Subject::from(&daemon.id))))
                .chain(environments)
        }
        fn holder(subject: &Subject) -> Option<Subject> {
            match subject {
                Subject::Local | Subject::MachineAsset(_) | Subject::Network(_) | Subject::Thing { kind: _, name: _ } => Some(subject.clone()),
                Subject::Zone(zone) => Some(Subject::from(zone)),
                Subject::Peering { network, .. } => Some(Subject::Network(network.clone())),
                Subject::Owner(Owner::App { app, .. }) | Subject::Variable { app, .. } | Subject::Process(ProcessReference { app, .. }) => Some(Subject::from(app)),
                Subject::Row(row) => match row.as_ref() {
                    Row::Route { zone, .. } => Some(Subject::from(zone)),
                    Row::Place { thing: Thing::Process(ProcessReference { app, .. }) } | Row::Override { app } => Some(Subject::from(app)),
                    Row::Place { thing: Thing::Container(id) } => Some(Subject::from(id)),
                    Row::Place { thing: Thing::Daemon(id) } => Some(Subject::from(id)),
                    Row::Place { thing: Thing::Instance(id) } => Some(Subject::from(id)),
                    Row::Place { thing: Thing::Part(_) } => None,
                },
                Subject::Backend
                | Subject::Prefix(_)
                | Subject::Owner(Owner::Backend { name: _ })
                | Subject::Port(_)
                | Subject::Folder(_)
                | Subject::Program(_)
                | Subject::Image(_)
                | Subject::Registry(_)
                | Subject::Secret(_)
                | Subject::Config { .. } => None,
            }
        }
        let index = grouped::<_, _, Vec<_>>(records(document).map(|(subject, path)| (subject, [path])));
        let held = |subject: &Subject| index.get(subject).map_or_default(Vec::as_slice);
        let stated = environment.map_or(Subject::Local, |named| Subject::from(&named.id));
        let locate = |refusal: &Refusal| {
            let scoped = |subject: &Subject| matches!(subject, Subject::Local | Subject::Thing { kind: Kind::Environment, .. });
            let (subject, scope, duplicates) = match refusal {
                Refusal::Duplicate { subject, by } => (subject.clone(), by.iter().next().filter(|subject| by.len() == NonZero::<usize>::MIN && scoped(subject)), Some(by)),
                Refusal::Unresolved { subject, within, .. } => (subject.clone(), Some(&**within), None),
                Refusal::Unhonored { subject, within, .. } => ((**subject).clone(), Some(&**within), None),
                Refusal::Cycle { daemon, within } => (Subject::from(daemon), Some(&**within), None),
                Refusal::Value { .. } => (Subject::Backend, None, None),
            };
            let prefix = scope.filter(|subject| scoped(subject)).or(environment.map(|_| &stated)).and_then(|scope| held(scope).first());
            let shared = |path: &[Step]| !matches!(path.first(), Some(Step::Key(key)) if key == "environments" || key == LOCAL);
            let belongs = |path: &[Step]| prefix.is_none_or(|prefix| path.starts_with(prefix)) || shared(path);
            let exact = held(&subject).iter().filter(|path| belongs(path));
            let nearest = match duplicates {
                Some(by) => exact.last().or_else(|| by.iter().flat_map(held).filter(|path| belongs(path)).max()),
                None => exact.min_by_key(|path| shared(path)),
            }
            .or_else(|| holder(&subject).and_then(|subject| held(&subject).iter().find(|path| belongs(path))))
            .or(prefix);
            self.site(nearest.map_or_default(Vec::as_slice))
        };
        CliError::Refused(refusals.into_nonempty_iter().map(|refusal| Diagnostic { written: locate(&refusal), refusal }).collect())
    }

    fn site(&self, refused: &[Step]) -> Option<(PathBuf, NonZero<u32>)> {
        iter::successors(Some(refused), |path| path.split_last().map(|(_, parent)| parent)).find_map(|prefix| self.sites.get(prefix).cloned())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn emitted(directory: &Path, path: &OsStr) -> Result<(Written, Document), CliError> {
    const RUN: &str = "zirbana-";
    let definition = |language: Language| directory.join(language.file());
    let (typescript, python) = tokio::join!(fs_err::tokio::try_exists(definition(Language::TypeScript)), fs_err::tokio::try_exists(definition(Language::Python)));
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
    let opening = |source| CliError::Io { operation: Operation::Read, source };
    fs_err::tokio::File::open(definition(language)).await.map_err(opening)?.read(&mut [0]).await.map_err(opening)?;
    let folder = TempDir::with_prefix(RUN)?;
    let launching = |source| CliError::Io { operation: Operation::Start(language), source };
    let mut child = unset
        .iter()
        .fold(&mut Command::new(language.program()), |command, variable| command.env_remove(variable))
        .current_dir(directory)
        .env("PATH", path)
        .env("ZIRBANA_OUTDIR", folder.path())
        .args(arguments)
        .arg(language.file())
        .stdin(Stdio::null())
        .stdout(io::stderr())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(launching)?;
    let group = child.id().and_then(|pid| Pid::from_raw(pid.cast_signed())).map(|pid| {
        DropGuard::new(pid, |pid| {
            let _signaled = kill_process_group(pid, Signal::KILL);
        })
    });
    let status = child.wait().await.map_err(launching)?;
    let _dismissed = group.map(DropGuard::dismiss);
    status.exit_ok().map_err(|source| CliError::Failed { language, source })?;
    let unwritten = |output| {
        move |source: io::Error| match source.kind() {
            ErrorKind::NotFound => CliError::Unwritten { language, output },
            _ => source.into(),
        }
    };
    let (bytes, map) = tokio::join!(fs_err::tokio::read(folder.path().join("document.json")), fs_err::tokio::read(folder.path().join("written.json")));
    let (bytes, map) = (bytes.map_err(unwritten(Output::Document))?, map.map_err(unwritten(Output::Sites))?);
    let sites = read::<Vec<(Vec<Step>, PathBuf, NonZero<u32>)>>(&map).map_err(|source| CliError::Unmapped { language, source })?;
    let written = Written { bytes, sites: sites.into_iter().map(|(path, file, line)| (path, (file, line))).collect() };
    let decoded = match Document::validated(&written.bytes) {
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
