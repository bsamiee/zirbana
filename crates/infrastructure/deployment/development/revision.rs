use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::Timestamp;
use secrecy::ExposeSecret;
use tokio::task::spawn_blocking;
use walkdir::{DirEntry, WalkDir};
use zirbana::errors::{Site, Subject};
use zirbana::reference::{Address, ProcessReference, Segment};
use zirbana::resource::Request;
use zirbana::secrets;
use zirbana::values::View;
use zirbana_build::{SourceError, WorkingTree};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Intent;

use super::builds::{Artifact, Prepared, Source};
use super::checkouts::Stack;
use super::environment::{Inputs, Lease, LocalEnvironment, Registries, Scope};
use super::settings::Settings;
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::definition::Definition;
use crate::errors::class::FailureClass;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run};
use crate::services::external::ExternalRequest;
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CAPTURES]

#[derive(Debug, Clone, Default)]
struct Names {
    reads: BTreeSet<PathBuf>,
    settings: BTreeSet<PathBuf>,
    schemas: BTreeSet<PathBuf>,
}

impl Names {
    fn modified(self) -> BTreeMap<PathBuf, Option<Timestamp>> {
        let below = self.schemas.iter().flat_map(|folder| WalkDir::new(folder).follow_links(true)).filter_map(Result::ok).map(DirEntry::into_path).collect::<Vec<_>>();
        let places = self.reads.into_iter().chain(self.settings).chain(self.schemas).chain(below);
        let modified = |place: &Path| Timestamp::try_from(fs_err::metadata(place).ok()?.modified().ok()?).ok();
        let stamped = places.map(|place| {
            let at = modified(&place);
            (place, at)
        });
        stamped.collect()
    }
}

#[derive(Debug, Clone)]
pub(super) struct Capture {
    pub(super) tree: WorkingTree,
    pub(super) named: BTreeMap<PathBuf, Option<Timestamp>>,
}

impl PartialEq for Capture {
    fn eq(&self, other: &Self) -> bool { self.tree.tree() == other.tree.tree() && self.named == other.named }
}

impl Capture {
    pub(super) async fn read(host: &Host, revision: Option<&Revision>, earlier: Option<&Self>) -> Result<Self, DeploymentError> {
        let names = revision.map_or_default(|revision| revision.declared.names.clone());
        let (tree, named) = tokio::join!(WorkingTree::read(&host.root, earlier.map(|earlier| &earlier.tree)), spawn_blocking(|| names.modified()));
        Ok(Self { tree: tree.map_err(unreadable)?, named: named.map_err(io::Error::from)? })
    }

    fn moved(&self, earlier: &Self, names: &BTreeSet<PathBuf>) -> bool { names.iter().any(|name| self.named.get(name) != earlier.named.get(name)) }
}

// --- [DECLARATIONS]

pub(super) struct Declared {
    definition: Arc<Definition>,
    stack: Stack,
    scope: Scope,
    intent: Intent<(), ServiceEngine>,
    selected: Intent<(), ServiceEngine>,
    recorded: Arc<Snapshot>,
    held: Secrets,
    shell: Secrets,
    registries: Arc<Registries>,
    names: Names,
}

impl PartialEq for Declared {
    fn eq(&self, other: &Self) -> bool {
        let values = |secrets: &Secrets| secrets.names.iter().map(|(name, value)| (name.clone(), value.expose_secret().to_owned())).collect::<BTreeMap<_, _>>();
        self.definition.bytes() == other.definition.bytes() && values(&self.held) == values(&other.held)
    }
}

impl Declared {
    async fn read(run: &Run, host: &Host, scope: &Scope, definition: Arc<Definition>, tree: &WorkingTree, lease: Option<Lease>) -> Result<(Self, Option<Lease>), DeploymentError> {
        let (document, home) = (definition.document(), EngineHome::User(&host.home));
        let stack = Stack::checkout(document, host);
        let opening = async || {
            let environment = LocalEnvironment::open(&definition, host, stack.clone(), scope.clone(), Some(Secrets::default()), run.parallel).await?;
            let settings = Settings::read(home, &stack.project.name).await?;
            let (shell, held) = LocalEnvironment::secrets(document, host, &environment.selected, settings).await?;
            Ok::<_, DeploymentError>((LocalEnvironment { held, ..environment }, shell))
        };
        let (environment, shell) = run.bounded(opening).await?;
        let lease = match lease {
            None if environment.needs_docker() => Some(environment.lease(run).await?),
            lease => lease,
        };
        let recorded = environment.addressed(run, lease.as_ref()).await?;
        let LocalEnvironment { scope, declared, selected, held, registries, .. } = environment;
        let names = names(host, &definition, tree, shell.is_ambient().then(|| Settings::path(home, &stack.project.name)));
        Ok((Self { definition: Arc::clone(&definition), stack, scope, intent: declared, selected, recorded, held, shell, registries, names }, lease))
    }

    pub(super) fn definition(&self) -> &Definition { &self.definition }

    pub(super) fn environment<'held>(&'held self, run: &Run, host: &'held Host) -> LocalEnvironment<'held> {
        LocalEnvironment {
            definition: Some(&self.definition),
            document: self.definition.document(),
            host,
            stack: self.stack.clone(),
            declared: self.intent.clone(),
            selected: self.selected.clone(),
            connections: None,
            recorded: Arc::clone(&self.recorded),
            held: self.held.clone(),
            shell: Some(self.shell.clone()),
            registries: Arc::clone(&self.registries),
            bound: run.parallel,
            scope: self.scope.clone(),
        }
    }

    pub(super) fn artifact(&self, process: &Address) -> Option<Artifact> {
        let ProcessReference { app, process } = ProcessReference::try_from(process).ok()?;
        let app = self.definition.document().app(app.name())?;
        Some(Artifact::new(app, app.process(&process)?, true))
    }

    pub(super) fn declares(&self, address: &Address) -> bool {
        match address.segments() {
            [Segment::Machine(_), ..] => true,
            [owner, Segment::Artifacts | Segment::Release | Segment::Runtime] => self.intent.dependencies.declares(&owner.clone().into()),
            _ => {
                let view = View { document: self.definition.document(), environment: None };
                self.intent.dependencies.declares(address) || ExternalRequest::declared(view).any(|bound| bound.address == *address)
            }
        }
    }
}

// --- [REVISIONS]

pub(super) struct Revision {
    pub(super) capture: Capture,
    pub(super) declared: Arc<Declared>,
    pub(super) lease: Option<Lease>,
    pub(super) sources: BTreeMap<Artifact, Result<Source, Arc<DeploymentError>>>,
    schemas: SchemaInputs,
    unread: Vec<(Address, Arc<DeploymentError>)>,
}

impl Revision {
    pub(super) async fn read(run: &Run, host: &Host, scope: &Scope, capture: Capture, earlier: Option<Arc<Self>>) -> Result<Arc<Self>, DeploymentError> {
        let began = Timestamp::now();
        let edited = earlier.as_ref().map(|earlier| (earlier, capture.tree.changes(&earlier.capture.tree)));
        let kept = edited
            .filter(|(earlier, edits)| earlier.declared.definition.is_affected_by(edits).is_none() && !capture.moved(&earlier.capture, &earlier.declared.names.reads))
            .map(|(earlier, _)| earlier);
        let definition = match kept {
            Some(earlier) => Arc::clone(&earlier.declared.definition),
            None => {
                let loaded = Definition::load(run, host).await?;
                let bound = run.bounded(async || loaded.bound(host).await).await?;
                Arc::new(bound.unwrap_or(loaded))
            }
        };
        let backend = &definition.document().backend;
        let former = earlier.as_ref().map(|earlier| &earlier.declared.definition.document().backend).filter(|former| *former != backend);
        former.map_or(Ok(()), |former| Err(Site::from(Subject::Backend).refuse(format!("changed from `{former}` to `{backend}`. Restart `up` to use the new checkout"))))?;
        let run = &run.within(definition.document().timeout);
        let (declared, lease) = match kept.filter(|earlier| !capture.moved(&earlier.capture, &earlier.declared.names.settings)) {
            Some(earlier) => (Arc::clone(&earlier.declared), earlier.lease.clone()),
            None => {
                let lease = earlier.as_ref().and_then(|earlier| earlier.lease.clone());
                let (declared, lease) = Declared::read(run, host, scope, Arc::clone(&definition), &capture.tree, lease).await.map_err(|failure| definition.with_source(failure))?;
                (Arc::new(declared), lease)
            }
        };
        let names = declared.names.clone();
        let named = spawn_blocking(|| names.modified()).await.map_err(io::Error::from)?;
        let named = named.into_iter().map(|(place, at)| (place, at.filter(|at| *at <= began))).collect();
        let environment = declared.environment(run, host);
        let reading = async || {
            let (schemas, unread) = environment.schemas().await;
            let sources = match &lease {
                Some(lease) if !environment.selected.processes.is_empty() => environment.sources(capture.tree.clone(), lease, earlier.as_deref()).await?,
                Some(_) | None => BTreeMap::new(),
            };
            Ok::<_, DeploymentError>((schemas, unread, sources))
        };
        let (schemas, unread, sources) = run.bounded(reading).await.map_err(|failure| definition.with_source(failure))?;
        Ok(Arc::new(Self { capture: Capture { named, ..capture }, declared, lease, sources, schemas, unread }))
    }

    pub(super) fn source(&self, artifact: &Artifact) -> Option<&Source> { self.sources.get(artifact)?.as_ref().ok() }

    pub(super) fn redeclares(&self, earlier: &Self) -> bool {
        !(Arc::ptr_eq(&self.declared, &earlier.declared) || self.declared == earlier.declared) || self.schemas.folders() != earlier.schemas.folders()
    }

    pub(super) fn inputs(&self, prepared: BTreeMap<Artifact, Arc<Prepared>>, unbuilt_tasks: BTreeSet<Address>) -> Inputs {
        let tasks = prepared.keys().filter_map(|artifact| self.source(artifact)).flat_map(|source| source.tasks.clone()).collect();
        Inputs { revision: Some(name(&self.capture.tree)), schemas: self.schemas.clone(), unread: self.unread.clone(), prepared, tasks, unbuilt_tasks }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn name(tree: &WorkingTree) -> String { tree.tree().to_hex_with_len(9).to_string() }

fn unreadable(failure: SourceError) -> DeploymentError { DeploymentError::foreign(FailureClass::Unavailable, failure).during("capture the files of the checkout") }

fn names(host: &Host, definition: &Definition, tree: &WorkingTree, settings: Option<PathBuf>) -> Names {
    let document = definition.document();
    let tracked = tree.paths().collect::<BTreeSet<_>>();
    let is_tracked = |read: &&Path| tracked.range::<&Path, _>(*read..).next().is_some_and(|next| next.starts_with(read));
    let databases = document.apps.iter().flat_map(|app| app.resources.values().filter_map(Request::try_as_postgres_ref).map(move |database| (app, database)));
    let schemas = databases.filter_map(|(app, database)| Some(host.root.join(&*app.structure(database)?.folder)));
    let sealed = match document.secret_sources(None).application {
        secrets::Source::Sealed { file, .. } => Some(host.workspace().join(&**file)),
        _ => None,
    };
    Names { reads: definition.reads().filter(|read| !is_tracked(read)).map(|read| host.root.join(read)).collect(), settings: sealed.into_iter().chain(settings).collect(), schemas: schemas.collect() }
}
