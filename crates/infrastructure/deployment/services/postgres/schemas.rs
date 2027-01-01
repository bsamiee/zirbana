use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::{StreamExt, stream};
use zirbana::errors::grouped;
use zirbana::reference::Address;
use zirbana::resource::postgres::Structure;
use zirbana_docker::ProjectClient;
use zirbana_placement::catalog::postgres_image;
use zirbana_placement::services::{Instance, ServicePlacement, Share};
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::Evaluation;
use zirbana_postgres::hazards::Hazard;
use zirbana_postgres::installation::QualifiedName;
use zirbana_postgres::partitions::Partitioning;
use zirbana_postgres::schema::execution::{Limits, Review};
use zirbana_postgres::schema::{Declaration, Desired, version};
use zirbana_provisioning::desired::ObservedState;
use zirbana_registry::PinnedImage;

use crate::DeploymentError;
use crate::changes::observation::ResourceObservation;
use crate::containers::pinned;
use crate::services::postgres::invalid;
use crate::state::Snapshot;
use crate::state::release::Contents;
use crate::state::retention::OpenJobs;
use crate::state::work::{Work, observed};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct DeclaredSchema<'held> {
    pub(crate) owner: Address,
    pub(crate) structure: Cow<'held, Structure>,
    pub(crate) image: Result<PinnedImage, DeploymentError>,
}

impl<'held> DeclaredSchema<'held> {
    pub(crate) fn served<P: ServicePlacement + 'held>(instances: impl IntoIterator<Item = &'held Instance<P>>) -> impl Iterator<Item = Self> {
        SchemaInputs::declarations(instances).filter_map(|(instance, share, structure)| {
            let installation = instance.postgres_installation().map_err(invalid(instance.name())).transpose()?;
            let image = installation.map(|installation| pinned(postgres_image(&installation)));
            Some(Self { owner: share.owner.clone(), structure: Cow::Borrowed(structure), image })
        })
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

#[derive(Debug, Clone)]
pub(crate) enum SchemaInput {
    Captured(Box<CapturedSchema>),
    Applied { digest: String, needed: String, is_awaited: bool },
}

impl SchemaInput {
    pub(crate) fn desired<'run>(&'run self, docker: Option<&'run ProjectClient>, needed_versions: &'run BTreeSet<String>, former_versions: &'run BTreeSet<String>) -> Option<Desired<'run>> {
        match self {
            Self::Captured(captured) => docker.map(|docker| {
                Desired::Declared(Declaration {
                    files: &captured.files,
                    evaluation: Evaluation { docker, image: &captured.image },
                    allowed_hazards: &captured.approved,
                    renames: &captured.source.renames,
                    partitions: &captured.partitions,
                    needed_versions,
                    former_versions,
                    limits: Limits { lock_timeout: captured.source.lock_timeout.into(), .. },
                    reviewed: captured.reviewed.as_deref(),
                })
            }),
            Self::Applied { is_awaited, .. } => Some(if *is_awaited { Desired::Restored } else { Desired::Unchanged }),
        }
    }

    pub(crate) fn digest(&self) -> String {
        match self {
            Self::Captured(captured) => version(&captured.files),
            Self::Applied { digest, .. } => digest.clone(),
        }
    }

    pub(in crate::services) const fn captured(&self) -> Option<&CapturedSchema> { if let Self::Captured(captured) = self { Some(captured) } else { None } }
    pub(in crate::services) const fn returning(&self) -> Option<&String> { if let Self::Applied { needed, .. } = self { Some(needed) } else { None } }
    pub(super) fn files(&self) -> Option<Vec<PathBuf>> { self.captured().map(|captured| captured.files.keys().cloned().collect()) }
    pub(super) fn absent(&self) -> ResourceObservation { ResourceObservation { observed: self.files().map(|files| observed::Schema::First(files).into()), ..ObservedState::Absent.into() } }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SchemaInputs(BTreeMap<Address, Result<SchemaInput, DeploymentError>>);

impl SchemaInputs {
    pub(crate) async fn capture<'held>(
        read: impl AsyncFn(&Path) -> Result<Arc<BTreeMap<PathBuf, Vec<u8>>>, PostgresError>,
        declared: impl IntoIterator<Item = DeclaredSchema<'held>>,
        bound: NonZero<usize>,
    ) -> Self {
        let declarations = declared.into_iter().map(|schema| (schema.structure.folder.to_path_buf(), [schema]));
        let reading = stream::iter(grouped::<_, _, Vec<_>>(declarations)).map(async |(folder, users)| {
            let files = read(&folder).await.map_err(Arc::new);
            let captured = users.into_iter().map(|DeclaredSchema { owner, structure, image }| {
                let (approved, partitions) = (structure.approved(), structure.partitioned());
                let input =
                    files.clone().map_err(DeploymentError::from).and_then(|files| Ok(CapturedSchema { files, source: structure.into_owned(), approved, partitions, image: image?, reviewed: None }));
                (owner, input.map(|captured| SchemaInput::Captured(Box::new(captured))))
            });
            captured.collect::<Vec<_>>()
        });
        Self(reading.buffer_unordered(bound.get()).flat_map(stream::iter).collect().await)
    }

    pub(crate) fn applied<'held>(declared: impl IntoIterator<Item = DeclaredSchema<'held>>, state: &Snapshot, returning: impl Fn(&Address) -> Option<String>) -> Self {
        let awaited = state.awaited_addresses();
        let databases = declared.into_iter().filter_map(|DeclaredSchema { owner, .. }| {
            let digest = applied(state, &owner)?.to_owned();
            let needed = returning(&owner).unwrap_or_else(|| digest.clone());
            let is_awaited = awaited.contains(&owner);
            Some((owner, Ok(SchemaInput::Applied { digest, needed, is_awaited })))
        });
        Self(databases.collect())
    }

    pub(crate) fn is_unread(&self, owner: &Address) -> bool { self.0.get(owner).is_some_and(Result::is_err) }
    pub(crate) fn unread(&self) -> impl Iterator<Item = (Address, DeploymentError)> { self.0.iter().filter_map(|(owner, input)| Some((owner.clone(), input.as_ref().err()?.clone()))) }
    pub(crate) fn get(&self, owner: &Address) -> Option<&SchemaInput> { self.0.get(owner)?.as_ref().ok() }
    pub(crate) fn digests(&self) -> BTreeMap<Address, String> { self.0.iter().filter_map(|(owner, input)| Some((owner.clone(), input.as_ref().ok()?.digest()))).collect() }

    pub(crate) fn folders(&self) -> BTreeMap<PathBuf, Arc<BTreeMap<PathBuf, Vec<u8>>>> {
        self.0.values().flatten().filter_map(SchemaInput::captured).map(|captured| (captured.source.folder.to_path_buf(), Arc::clone(&captured.files))).collect()
    }

    pub(crate) fn first<'share, P: 'share>(&self, instances: impl IntoIterator<Item = &'share Instance<P>>) -> impl Iterator<Item = (&'share Address, ResourceObservation)> {
        Self::declarations(instances).filter_map(move |(_, share, _)| Some((&share.owner, self.get(&share.owner)?.absent())))
    }

    pub(crate) fn without_files(&self) -> Self {
        let emptied = |captured: &CapturedSchema| SchemaInput::Captured(Box::new(CapturedSchema { files: Arc::default(), reviewed: None, ..captured.clone() }));
        let databases = self.0.iter().filter_map(|(owner, input)| Some((owner.clone(), input.as_ref().map(|input| input.captured().map(emptied)).transpose()?.map_err(Clone::clone))));
        Self(databases.collect())
    }

    pub(crate) fn beside(self, other: Self) -> Self { Self(self.0.into_iter().chain(other.0).collect()) }

    pub(crate) fn review(&mut self, mut reviewed: impl FnMut(&Address) -> Result<Option<Review>, DeploymentError>) -> Result<(), DeploymentError> {
        self.0.iter_mut().try_for_each(|(owner, input)| {
            if let Ok(SchemaInput::Captured(captured)) = input {
                captured.reviewed = reviewed(owner)?.map(Arc::new);
            }
            Ok(())
        })
    }

    fn declarations<'placement, P: 'placement>(
        instances: impl IntoIterator<Item = &'placement Instance<P>>,
    ) -> impl Iterator<Item = (&'placement Instance<P>, &'placement Share, &'placement Structure)> {
        instances.into_iter().flat_map(|instance| instance.shares.iter().filter_map(move |share| Some((instance, share, share.structure()?))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn applied<'state>(state: &'state Snapshot, database: &Address) -> Option<&'state str> {
    match state.work(database)? {
        Work::Share(share) => share.schema.as_deref(),
        Work::Endpoint(endpoint) => endpoint.schema.as_deref(),
        _ => None,
    }
}

pub(in crate::services) fn former(state: &Snapshot, database: &Address) -> BTreeSet<String> {
    state.released().filter_map(|(_, request)| request.work_of::<Contents>()?.schema(database)).map(str::to_owned).collect()
}

pub(in crate::services) fn needed(state: &Snapshot, database: &Address) -> BTreeSet<String> {
    state.retained(&OpenJobs::Unread).iter().filter_map(|release| release.schema(database)).map(str::to_owned).collect()
}
