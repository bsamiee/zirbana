use core::iter;
use core::num::{NonZero, ParseIntError};
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{self, Stdio};

use futures::{TryStreamExt as _, stream};
use nonempty_collections::NEVec;
use rustix::io::Errno;
use rustix::process::{Pid, RawPid, getuid, test_kill_process};
use serde::Deserialize;
use serde_path_to_error::Segment;
use tempfile::TempDir;
use tokio::io::AsyncReadExt as _;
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

#[derive(Clone, PartialEq, Deserialize)]
#[serde(untagged)]
enum Step {
    Index(usize),
    Key(String),
}

pub(crate) struct Written {
    pub(crate) bytes: Vec<u8>,
    sites: Vec<(Vec<Step>, PathBuf, NonZero<u32>)>,
    pub(crate) files: Vec<PathBuf>,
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
            let zoned = |path: Vec<Step>, zone: &Option<Zone>| zone.as_ref().map(|Zone::Cloudflare(zone)| (Subject::from(&zone.id), path));
            let local = &document.local;
            let environments = document.environments.iter().enumerate().flat_map(move |(index, environment)| {
                let within = move |word: &str| vec![key("environments"), Step::Index(index), key(word)];
                let routes = environment.routes.iter().enumerate();
                let zone = move |route| [within("routes"), vec![Step::Index(route), key("zone")]].concat();
                let routes = routes.filter_map(move |(route, held)| zoned(zone(route), &held.zone));
                iter::once((Subject::from(&environment.id), vec![key("environments"), Step::Index(index)]))
                    .chain(listed(within("machines"), environment.machines.iter().map(|machine| Subject::from(&machine.id))))
                    .chain(listed(within("instances"), environment.instances.iter().map(|instance| Subject::from(&instance.id))))
                    .chain(listed(within("containers"), environment.containers.iter().map(|container| Subject::from(&container.id))))
                    .chain(listed(within("daemons"), environment.daemons.iter().map(|daemon| Subject::from(&daemon.id))))
                    .chain(zoned(within("zone"), &environment.zone))
                    .chain(routes)
            });
            iter::once((Subject::Local, vec![key(LOCAL)]))
                .chain(listed(vec![key("apps")], document.apps.iter().map(|app| Subject::from(&app.id))))
                .chain(listed(vec![key(LOCAL), key("containers")], local.containers.iter().map(|container| Subject::from(&container.id))))
                .chain(listed(vec![key(LOCAL), key("daemons")], local.daemons.iter().map(|daemon| Subject::from(&daemon.id))))
                .chain(environments)
                .collect()
        }
        fn holder(subject: &Subject) -> Option<Subject> {
            match subject {
                Subject::Local | Subject::Thing { kind: _, name: _ } => Some(subject.clone()),
                Subject::Zone(zone) | Subject::Row(Row::Route { zone, subdomain: _, path: _ }) => Some(Subject::from(zone)),
                Subject::Owner(Owner::App { app, key: _ })
                | Subject::Variable { app, name: _ }
                | Subject::Process(ProcessReference { app, process: _ })
                | Subject::Row(Row::Place { thing: Thing::Process(ProcessReference { app, process: _ }) } | Row::Set { app }) => Some(Subject::from(app)),
                Subject::Row(Row::Place { thing: Thing::Container(id) }) => Some(Subject::from(id)),
                Subject::Row(Row::Place { thing: Thing::Daemon(id) }) => Some(Subject::from(id)),
                Subject::Row(Row::Place { thing: Thing::Instance(id) }) => Some(Subject::from(id)),
                Subject::Backend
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
        let held = |subject: &Subject| holder(subject).and_then(|holder| index.get(&holder)).map_or_default(Vec::as_slice);
        let stated = environment.map_or(Subject::Local, |named| Subject::from(&named.id));
        let (holders, within) = match refusals.first() {
            Refusal::Duplicate { subject, by } => {
                let single = by.iter().next().filter(|_| by.len() == NonZero::<usize>::MIN);
                (held(subject).iter().rev().collect::<Vec<_>>(), single)
            }
            Refusal::Unresolved { subject, names: _, within } => (held(subject).iter().collect(), Some(&**within)),
            Refusal::Unhonored { subject, field: _, by: _, within } => (held(subject).iter().collect(), Some(&**within)),
            Refusal::Cycle { daemon, within } => (held(&Subject::from(daemon)).iter().collect(), Some(&**within)),
            Refusal::Value { rule: _, found: _ } => (Vec::new(), None),
        };
        let scope = held(within.unwrap_or(&stated)).first();
        let holder = holders.iter().find(|path| scope.is_some_and(|prefix| path.starts_with(prefix))).or_else(|| holders.first());
        let written = self.site(holder.map_or_default(|path| path.as_slice()));
        CliError::Refused { refusals, written }
    }

    fn site(&self, refused: &[Step]) -> Option<(PathBuf, NonZero<u32>)> {
        let nearest = self.sites.iter().filter(|(path, _, _)| refused.starts_with(path)).max_by_key(|(path, _, _)| path.len());
        nearest.map(|(_, written, line)| (written.clone(), *line))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn emitted(home: &Path) -> Result<(Written, Document), CliError> {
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
    let own = getuid().as_raw();
    let mut entries = fs_err::tokio::read_dir(tempfile::env::temp_dir()).await?;
    let entries = stream::poll_fn(|cx| entries.poll_next_entry(cx).map(Result::transpose));
    let stale = entries.try_filter(|entry| {
        let name = entry.file_name();
        let engine = name.to_str().and_then(|text| text.strip_prefix(RUN)?.split_once('-')).map(|(pid, _)| pid.parse::<RawPid>());
        let stale = match engine {
            Some(Ok(raw)) => Pid::from_raw(raw).is_some_and(|pid| test_kill_process(pid) == Err(Errno::SRCH)),
            Some(Err(ParseIntError { .. })) | None => false,
        };
        core::future::ready(stale)
    });
    let owned = stale.try_filter_map(async |entry| match entry.metadata().await {
        Ok(held) => Ok((held.is_dir() && held.uid() == own).then(|| entry.path())),
        Err(gone) if gone.kind() == ErrorKind::NotFound => Ok(None),
        Err(unread) => Err(unread),
    });
    owned.try_for_each(async |path| fs_err::tokio::remove_dir_all(path).await.or_else(|unremoved| (unremoved.kind() == ErrorKind::NotFound).ok_or(unremoved))).await?;
    let folder = TempDir::with_prefix(format!("{RUN}{}-", process::id()))?;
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
    let sites = read(&map).map_err(|source| CliError::Unmapped { language, source })?;
    let written = Written { bytes, sites, files: Vec::new() };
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
    Ok((Written { files: zirbana_deployment::kept(&decoded, home)?, ..written }, decoded))
}
