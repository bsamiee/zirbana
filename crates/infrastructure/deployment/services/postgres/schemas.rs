use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::{StreamExt, stream};
use itertools::Itertools;
use zirbana::errors::grouped;
use zirbana::{names::Name, reference::Address, resource::postgres::Structure};
use zirbana_placement::catalog::postgres_image;
use zirbana_placement::services::{Instance, ServicePlacement, Share, ShareKind};
use zirbana_postgres::PostgresError;
use zirbana_postgres::databases::{DatabaseRefusal, Refusal};
use zirbana_postgres::docker::{Container, Evaluation};
use zirbana_postgres::hazards::Hazard;
use zirbana_postgres::installation::QualifiedName;
use zirbana_postgres::partitions::Partitioning;
use zirbana_postgres::schema::execution::{Limits, Review};
use zirbana_postgres::schema::{Declaration, Desired};
use zirbana_registry::PinnedImage;

use crate::DeploymentError;
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::containers::pinned;
use crate::continuity::lost_machine::Awaited;
use crate::services::postgres::invalid;
use crate::state::Snapshot;
use crate::state::release::{Contents, Schema};
use crate::state::retention::OpenJobs;
use crate::state::work::databases::{Database, Endpoint};
use crate::state::work::{Resource, Work, observed};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct DeclaredSchema<'held> {
    pub(crate) owner: Address,
    pub(crate) instance: Option<&'held Name>,
    pub(crate) database: &'held str,
    pub(crate) structure: Cow<'held, Structure>,
    pub(crate) image: Result<PinnedImage, DeploymentError>,
}

impl<'held> DeclaredSchema<'held> {
    pub(crate) fn served<P: ServicePlacement + 'held>(instances: impl IntoIterator<Item = &'held Instance<P>>) -> impl Iterator<Item = Self> {
        SchemaInputs::declarations(instances).filter_map(|(instance, share, structure)| {
            let installation = instance.postgres_installation().map_err(invalid(instance.name())).transpose()?;
            let image = installation.map(|installation| pinned(postgres_image(&installation)));
            Some(Self { owner: share.owner.clone(), instance: Some(instance.name()), database: share.object(), structure: Cow::Borrowed(structure), image })
        })
    }

    fn captured(self, files: Result<Arc<BTreeMap<PathBuf, Vec<u8>>>, Arc<PostgresError>>) -> Result<CapturedSchema, DeploymentError> {
        let Self { database, structure, image, .. } = self;
        let (approved, partitions) = (structure.approved(), structure.partitioned());
        let captured = CapturedSchema { files: files?, source: structure.into_owned(), approved, partitions, image: image?, reviewed: None };
        let misplaced = captured.declared().ordered().filter_map(Result::err);
        let misplaced = misplaced.map(|path| PostgresError::Database(DatabaseRefusal { database: database.to_owned(), reason: Refusal::SchemaFile { path: path.clone() } }).into());
        DeploymentError::all(misplaced)?;
        Ok(captured)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CapturedSchema {
    pub(crate) files: Arc<BTreeMap<PathBuf, Vec<u8>>>,
    pub(crate) source: Structure,
    pub(crate) approved: BTreeSet<Hazard>,
    partitions: BTreeMap<QualifiedName, Partitioning>,
    image: PinnedImage,
    pub(crate) reviewed: Option<Arc<Review>>,
}

impl CapturedSchema {
    pub(crate) fn declared(&self) -> Declaration<'_> {
        Declaration {
            files: &self.files,
            allowed_hazards: &self.approved,
            renames: &self.source.renames,
            partitions: &self.partitions,
            limits: Limits { lock_timeout: self.source.lock_timeout.into(), .. },
            reviewed: self.reviewed.as_deref(),
            ..
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum SchemaInput {
    Captured(Box<CapturedSchema>),
    Applied { digest: String, needed: String, is_awaited: bool },
}

impl SchemaInput {
    pub(crate) fn desired<'run>(&'run self, container: Option<Container<'run>>, needed_versions: &'run BTreeSet<String>, former_versions: &'run BTreeSet<String>) -> Option<Desired<'run>> {
        match self {
            Self::Captured(captured) => container.map(|Container { docker, project, .. }| {
                let evaluation = Evaluation { docker, namespace: &project.namespace, image: &captured.image };
                Desired::Declared { declaration: Declaration { needed_versions, former_versions, ..captured.declared() }, evaluation }
            }),
            Self::Applied { is_awaited, .. } => Some(if *is_awaited { Desired::Restored } else { Desired::Unchanged }),
        }
    }

    pub(in crate::services) const fn returning(&self) -> Option<&String> { if let Self::Applied { needed, .. } = self { Some(needed) } else { None } }

    pub(super) fn files(&self) -> Option<Vec<PathBuf>> {
        match self {
            Self::Captured(captured) => Some(captured.files.keys().cloned().collect()),
            Self::Applied { .. } => None,
        }
    }

    pub(super) fn absent(&self) -> ResourceObservation { ResourceObservation { observed: self.files().map(|files| observed::Schema::First(files).into()), ..ObservedState::Absent.into() } }

    pub(crate) fn digest(&self) -> String {
        match self {
            Self::Captured(captured) => captured.declared().digest(),
            Self::Applied { digest, .. } => digest.clone(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SchemaInputs {
    databases: BTreeMap<Address, (Option<Name>, SchemaInput)>,
    unread: BTreeSet<Address>,
}

impl SchemaInputs {
    fn declarations<'placement, P: 'placement>(
        instances: impl IntoIterator<Item = &'placement Instance<P>>,
    ) -> impl Iterator<Item = (&'placement Instance<P>, &'placement Share, &'placement Structure)> {
        instances.into_iter().flat_map(|instance| {
            instance.shares.iter().filter_map(move |share| {
                let ShareKind::Database { structure: Some(sql), .. } = &share.kind else { return None };
                Some((instance, share, sql))
            })
        })
    }

    pub(crate) fn relocate<P>(&mut self, instances: &[Instance<P>]) {
        for (instance, share, _) in Self::declarations(instances) {
            if let Some((held, _)) = self.databases.get_mut(&share.owner) {
                *held = Some(instance.name().clone());
            }
        }
    }

    pub(crate) async fn capture<'held>(
        read: impl AsyncFn(&Path) -> Result<Arc<BTreeMap<PathBuf, Vec<u8>>>, PostgresError>,
        declared: impl IntoIterator<Item = DeclaredSchema<'held>>,
        bound: NonZero<usize>,
    ) -> (Self, Vec<(Address, DeploymentError)>) {
        let declarations = declared.into_iter().map(|schema| (schema.structure.folder.to_path_buf(), [schema]));
        let reading = stream::iter(grouped::<_, _, Vec<_>>(declarations)).map(async |(folder, users)| (read(&folder).await.map_err(Arc::new), users));
        let folders = reading.buffered(bound.get()).collect::<Vec<_>>().await;
        let users = folders.into_iter().flat_map(|(read, users)| users.into_iter().map(move |schema| (read.clone(), schema)));
        let captured = users.map(|(read, schema)| {
            let (owner, instance) = (schema.owner.clone(), schema.instance.cloned());
            match schema.captured(read) {
                Ok(captured) => Ok((owner, (instance, SchemaInput::Captured(Box::new(captured))))),
                Err(error) => Err((owner, error)),
            }
        });
        let (databases, failed): (_, Vec<_>) = captured.partition_result();
        (Self { databases, unread: failed.iter().map(|(owner, _)| owner.clone()).collect() }, failed)
    }

    pub(crate) fn applied<'held>(declared: impl IntoIterator<Item = DeclaredSchema<'held>>, state: &Snapshot, returning: impl Fn(&Address) -> Option<String>) -> Self {
        let awaited = Awaited::of(state).addresses(state);
        let databases = declared.into_iter().filter_map(|DeclaredSchema { owner, instance, .. }| {
            let digest = applied(state, &owner)?.to_owned();
            let needed = returning(&owner).unwrap_or_else(|| digest.clone());
            let is_awaited = awaited.contains(&owner);
            Some((owner, (instance.cloned(), SchemaInput::Applied { digest, needed, is_awaited })))
        });
        Self { databases: databases.collect(), unread: BTreeSet::new() }
    }

    pub(crate) fn beside(self, other: Self) -> Self { Self { databases: self.databases.into_iter().chain(other.databases).collect(), unread: &self.unread | &other.unread } }

    pub(crate) fn is_unread(&self, owner: &Address) -> bool { self.unread.contains(owner) }

    pub(crate) fn first(&self) -> impl Iterator<Item = (&Address, ResourceObservation)> {
        self.databases.iter().filter(|(_, (instance, _))| instance.is_some()).map(|(owner, (_, input))| (owner, input.absent()))
    }

    pub(crate) fn review(&mut self, mut reviewed: impl FnMut(&Address) -> Result<Option<Review>, DeploymentError>) -> Result<(), DeploymentError> {
        self.databases
            .iter_mut()
            .filter_map(|(owner, (_, input))| match input {
                SchemaInput::Captured(captured) => Some((owner, captured)),
                SchemaInput::Applied { .. } => None,
            })
            .try_for_each(|(owner, captured)| reviewed(owner).map(|reviewed| captured.reviewed = reviewed.map(Arc::new)))
    }

    pub(crate) fn without_files(&self) -> Self {
        let databases = self.databases.iter().filter_map(|(owner, (instance, input))| match input {
            SchemaInput::Captured(captured) =>
                Some((owner.clone(), (instance.clone(), SchemaInput::Captured(Box::new(CapturedSchema { files: Arc::default(), reviewed: None, ..CapturedSchema::clone(captured) }))))),
            SchemaInput::Applied { .. } => None,
        });
        Self { databases: databases.collect(), unread: self.unread.clone() }
    }

    pub(crate) fn digests(&self) -> impl Iterator<Item = Schema> {
        self.databases.iter().map(|(owner, (instance, input))| Schema { instance: instance.clone().map(Into::into), owner: owner.clone(), digest: input.digest() })
    }

    pub(crate) fn folders(&self) -> BTreeMap<PathBuf, Arc<BTreeMap<PathBuf, Vec<u8>>>> {
        let captured = self.databases.values().filter_map(|(_, input)| match input {
            SchemaInput::Captured(captured) => Some((captured.source.folder.to_path_buf(), Arc::clone(&captured.files))),
            SchemaInput::Applied { .. } => None,
        });
        captured.collect()
    }

    pub(crate) fn at_endpoint(&self, owner: &Address) -> Option<&SchemaInput> { self.databases.get(owner).filter(|(instance, _)| instance.is_none()).map(|(_, input)| input) }

    pub(crate) fn get(&self, instance: &Name, owner: &Address, structure: &Structure) -> Option<&SchemaInput> {
        let (held, input) = self.databases.get(owner)?;
        (held.as_ref() == Some(instance) && !matches!(input, SchemaInput::Captured(captured) if captured.source != *structure)).then_some(input)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn applied<'state>(state: &'state Snapshot, database: &Address) -> Option<&'state str> {
    match state.work(database)? {
        Work::Database(Database { schema, .. }) => schema.as_deref(),
        Work::Endpoint(Endpoint { declared, .. }) => declared.as_ref()?.schema.as_deref(),
        _ => None,
    }
}

pub(in crate::services) fn former(state: &Snapshot, database: &Address) -> BTreeSet<String> {
    state.released().filter_map(|(_, request)| Contents::work(&request.work)?.schema(database)).map(str::to_owned).collect()
}

pub(in crate::services) fn needed(state: &Snapshot, database: &Address) -> BTreeSet<String> {
    state.retained(&OpenJobs::Unread).iter().filter_map(|release| release.schema(database)).map(str::to_owned).collect()
}
