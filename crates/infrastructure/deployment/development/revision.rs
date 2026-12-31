use core::future::ready;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::Timestamp;
use secrecy::ExposeSecret;
use tokio::task::spawn_blocking;
use walkdir::{DirEntry, WalkDir};
use zirbana::errors::{Site, Subject};
use zirbana::reference::{Address, Kind, ProcessReference, Segment};
use zirbana::resource::Request;
use zirbana::secrets;
use zirbana::values::View;
use zirbana_build::WorkingTree;

use super::builds::{Artifact, Files};
use super::environment::{Lease, LocalEnvironment, Scope, Selection};
use super::settings::Settings;
use crate::DeploymentError;
use crate::accounts::{Accounts, Secrets};
use crate::definition::Definition;
use crate::errors::class::FailureClass;
use crate::host::{Host, Run};
use crate::operator::{Context, Shared};
use crate::services::external::ExternalRequest;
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
    fn of(context: &Context<'_>, definition: &Definition, tree: &WorkingTree, shell: &Secrets) -> Self {
        let root = &context.host.root;
        let tracked = tree.paths().collect::<BTreeSet<_>>();
        let is_tracked = |read: &&Path| tracked.range::<&Path, _>(*read..).next().is_some_and(|next| next.starts_with(read));
        let databases = context.document.apps.iter().flat_map(|app| app.resources.values().filter_map(Request::try_as_postgres_ref).map(move |database| (app, database)));
        let sealed = if let secrets::Source::Sealed { file, .. } = context.secret_sources().application { Some(context.host.workspace().join(&**file)) } else { None };
        let settings = shell.is_ambient().then(|| Settings::path(context.home(), &context.project.name));
        Self {
            reads: definition.reads().filter(|read| !is_tracked(read)).map(|read| root.join(read)).collect(),
            settings: sealed.into_iter().chain(settings).collect(),
            schemas: databases.filter_map(|(app, database)| Some(root.join(&*app.structure(database)?.folder))).collect(),
        }
    }

    async fn modified(self) -> io::Result<BTreeMap<PathBuf, Option<Timestamp>>> {
        let reading = move || {
            let below = self.schemas.iter().flat_map(|folder| WalkDir::new(folder).follow_links(true)).filter_map(Result::ok).map(DirEntry::into_path).collect::<Vec<_>>();
            let places = self.reads.into_iter().chain(self.settings).chain(self.schemas).chain(below);
            let modified = |place: &Path| Timestamp::try_from(fs_err::metadata(place).ok()?.modified().ok()?).ok();
            places.map(|place| (modified(&place), place)).map(|(at, place)| (place, at)).collect()
        };
        Ok(spawn_blocking(reading).await?)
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
        let earlier = earlier.or(revision.map(|revision| &revision.capture));
        let (tree, named) = tokio::join!(WorkingTree::read(&host.root, earlier.map(|earlier| &earlier.tree)), names.modified());
        let tree = tree.map_err(|failure| DeploymentError::foreign(FailureClass::Unavailable, failure).during("capture the files of the checkout"))?;
        Ok(Self { tree, named: named? })
    }

    fn moved(&self, earlier: &Self, names: &BTreeSet<PathBuf>) -> bool { names.iter().any(|name| self.named.get(name) != earlier.named.get(name)) }
}

// --- [DECLARATIONS]

pub(super) struct Declared {
    definition: Arc<Definition>,
    accounts: Accounts,
    shared: Arc<Shared>,
    secrets: Secrets,
    selection: Arc<Selection>,
    recorded: Arc<Snapshot>,
    shell: Secrets,
    names: Names,
    pub(super) lease: Option<Lease>,
}

impl PartialEq for Declared {
    fn eq(&self, other: &Self) -> bool {
        let values = |declared: &Self| declared.secrets.names.iter().map(|(name, value)| (name.clone(), value.expose_secret().to_owned())).collect::<BTreeMap<_, _>>();
        self.definition.bytes() == other.definition.bytes() && values(self) == values(other)
    }
}

impl Declared {
    async fn read(context: &Context<'_>, scope: Scope, definition: &Arc<Definition>, tree: &WorkingTree, lease: Option<Lease>) -> Result<Self, DeploymentError> {
        let opening = async || {
            let settings = Settings::read(context.home(), &context.project.name).await?;
            LocalEnvironment::select(context, scope).await?.supplied(settings).await
        };
        let (environment, shell) = context.run.bounded(opening).await?;
        let LocalEnvironment { context, selection, recorded, lease, .. } = LocalEnvironment { lease, ..environment }.addressed().await?;
        let names = Names::of(&context, definition, tree, &shell);
        let Context { accounts, shared, secrets, .. } = context;
        Ok(Self { definition: Arc::clone(definition), accounts, shared, secrets, selection, recorded, shell, names, lease })
    }

    pub(super) fn definition(&self) -> &Definition { &self.definition }

    pub(super) fn environment<'held>(&'held self, run: &'held Run, host: &'held Host) -> LocalEnvironment<'held> {
        LocalEnvironment {
            context: self.definition.context(run, host).resuming(self.accounts.clone(), Arc::clone(&self.shared)).with_secrets(self.secrets.clone()),
            selection: Arc::clone(&self.selection),
            recorded: Arc::clone(&self.recorded),
            connections: None,
            shell: Some(self.shell.clone()),
            lease: self.lease.clone(),
        }
    }

    pub(super) fn artifacts(&self) -> impl Iterator<Item = Artifact> { self.definition.document().apps.iter().flat_map(|app| app.processes().map(|(_, process)| Artifact::new(app, process, true))) }

    pub(super) fn artifact(&self, process: &Address) -> Option<Artifact> { Artifact::of(self.definition.document(), &ProcessReference::try_from(process).ok()?, true) }

    pub(super) fn declares(&self, address: &Address) -> bool {
        let declares = |address: &Address| self.selection.declared.dependencies.declares(address);
        match (address.root(), address.kind(), address.parent()) {
            (Segment::Machine(_), ..) => true,
            (_, Kind::Artifacts | Kind::Release | Kind::Runtime, Some(owner)) => declares(&owner),
            _ => declares(address) || ExternalRequest::declared(View { document: self.definition.document(), environment: None }).any(|bound| bound.address == *address),
        }
    }
}

// --- [REVISIONS]

pub(super) struct Revision {
    pub(super) capture: Capture,
    pub(super) declared: Arc<Declared>,
    pub(super) files: Arc<Files>,
}

impl Revision {
    pub(super) async fn read(run: &Run, host: &Host, scope: &Scope, capture: Capture, earlier: Option<Arc<Self>>) -> Result<Arc<Self>, DeploymentError> {
        let began = Timestamp::now();
        let keeps = |earlier: &&Arc<Self>| {
            let edits = capture.tree.changes(&earlier.capture.tree);
            earlier.declared.definition.is_affected_by(&edits).is_none() && !capture.moved(&earlier.capture, &earlier.declared.names.reads)
        };
        let evaluated = earlier.as_ref().filter(keeps);
        let definition = match evaluated {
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
        let context = definition.context(run, host);
        let declared = match evaluated.filter(|earlier| !capture.moved(&earlier.capture, &earlier.declared.names.settings)) {
            Some(earlier) => Arc::clone(&earlier.declared),
            None => {
                let lease = earlier.as_ref().and_then(|earlier| earlier.declared.lease.clone());
                Arc::new(Declared::read(&context, scope.clone(), &definition, &capture.tree, lease).await.map_err(|failure| context.located(failure))?)
            }
        };
        let named = declared.names.clone().modified().await?;
        let named = named.into_iter().map(|(place, at)| (place, at.filter(|at| *at <= began))).collect();
        let environment = declared.environment(run, host);
        let former = earlier.as_ref().map(|earlier| &*earlier.files);
        let files = run.bounded(async || environment.files(ready(Ok(capture.tree.clone())), former).await).await.map_err(|failure| context.located(failure))?;
        Ok(Arc::new(Self { capture: Capture { named, ..capture }, declared, files: Arc::new(files) }))
    }

    pub(super) fn redeclares(&self, earlier: &Self) -> bool {
        !(Arc::ptr_eq(&self.declared, &earlier.declared) || self.declared == earlier.declared) || self.files.schemas.folders() != earlier.files.schemas.folders()
    }
}
