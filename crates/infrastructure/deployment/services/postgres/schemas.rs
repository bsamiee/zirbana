use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use serde_json::{Value, json};
use zirbana::errors::grouped;
use zirbana::{names::Name, reference::Address, resource::postgres::Structure};
use zirbana_placement::services::{Instance, Share, ShareKind};
use zirbana_postgres::PostgresError;
use zirbana_postgres::databases::{DatabaseRefusal, Refusal};
use zirbana_postgres::hazards::HazardKind;
use zirbana_postgres::schema::changes::{Lock, Work};
use zirbana_postgres::schema::{Comparison, Declaration, Desired, Reviewed};
use zirbana_provisioning::graph::{DataEffect, Interruption};

use crate::DeploymentError;
use crate::changes::ResourceObservation;
use crate::plan::report::Schema;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct CapturedSchema {
    pub(crate) files: Arc<BTreeMap<PathBuf, Vec<u8>>>,
    pub(crate) source: Structure,
    pub(crate) reviewed: Option<Reviewed>,
}

impl CapturedSchema {
    pub(crate) fn declared(&self) -> Declaration<'_> {
        Declaration { files: &self.files, allowed_hazards: &self.source.allow, lock_timeout: self.source.lock_timeout.into(), reviewed: self.reviewed.as_ref() }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum SchemaInput {
    Captured(CapturedSchema),
    Applied(String),
}

impl SchemaInput {
    pub(crate) fn desired(&self) -> Desired<'_> {
        match self {
            Self::Captured(captured) => captured.declared().into(),
            Self::Applied(digest) => Desired::Applied(digest),
        }
    }

    pub(crate) fn files(&self) -> Option<Vec<&PathBuf>> {
        match self {
            Self::Captured(captured) => Some(captured.files.keys().collect()),
            Self::Applied(_) => None,
        }
    }

    pub(crate) fn first(&self) -> Value { self.files().map_or(Value::Null, |files| json!({ "schema": { "first": files } })) }

    pub(crate) fn may_lose(&self) -> bool { matches!(self, Self::Captured(captured) if may_lose(&captured.source)) }

    fn digest(&self) -> String {
        match self {
            Self::Captured(captured) => captured.declared().digest(),
            Self::Applied(digest) => digest.clone(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SchemaInputs {
    databases: BTreeMap<Address, (Name, SchemaInput)>,
    unread: BTreeSet<Address>,
}

impl SchemaInputs {
    fn declarations<'placement, P: 'placement>(
        instances: impl IntoIterator<Item = &'placement Instance<P>>,
        includes: impl Fn(&Address) -> bool,
    ) -> impl Iterator<Item = (&'placement Name, &'placement Share, &'placement Structure)> {
        instances
            .into_iter()
            .flat_map(|instance| {
                instance.shares.iter().filter_map(move |share| {
                    let ShareKind::Database { structure: Some(sql), .. } = &share.kind else { return None };
                    Some((instance.name(), share, sql))
                })
            })
            .filter(move |(_, share, _)| includes(&share.owner))
    }

    pub(crate) fn relocate<P>(&mut self, instances: &[Instance<P>]) {
        for (instance, share, _) in Self::declarations(instances, |_| true) {
            if let Some((held, _)) = self.databases.get_mut(&share.owner) {
                held.clone_from(instance);
            }
        }
    }

    pub(crate) async fn capture<'placement, P: 'placement>(
        read: impl AsyncFn(&Path) -> Result<Arc<BTreeMap<PathBuf, Vec<u8>>>, PostgresError>,
        instances: impl IntoIterator<Item = &'placement Instance<P>>,
        bound: NonZero<usize>,
        includes: impl Fn(&Address) -> bool,
    ) -> (Self, Vec<(Address, DeploymentError)>) {
        let declarations = Self::declarations(instances, includes).map(|user @ (_, _, sql)| (&*sql.folder, [user]));
        let reading = stream::iter(grouped::<_, _, Vec<_>>(declarations)).map(async |(folder, users)| (read(folder).await.map_err(Arc::new), users));
        let folders = reading.buffered(bound.get()).collect::<Vec<_>>().await;
        let (databases, failed): (_, Vec<_>) = folders.iter().flat_map(|(read, users)| users.iter().map(move |&user| (read, user))).partition_map(|(read, (instance, share, sql))| {
            let owner = share.owner.clone();
            let files = match read {
                Ok(files) => Arc::clone(files),
                Err(error) => return Either::Right((owner, Arc::clone(error).into())),
            };
            let captured = CapturedSchema { files, source: sql.clone(), reviewed: None };
            let misplaced = captured
                .declared()
                .ordered()
                .filter_map(Result::err)
                .map(|path| PostgresError::Database(DatabaseRefusal { database: share.object().to_owned(), reason: Refusal::SchemaFile { path: path.clone() } }).into());
            match DeploymentError::all(misplaced) {
                Ok(()) => Either::Left((owner, (instance.clone(), SchemaInput::Captured(captured)))),
                Err(error) => Either::Right((owner, error)),
            }
        });
        (Self { databases, unread: failed.iter().map(|(owner, _)| owner.clone()).collect() }, failed)
    }

    pub(crate) fn applied<'placement, P: 'placement>(instances: impl IntoIterator<Item = &'placement Instance<P>>, state: &Snapshot, includes: impl Fn(&Address) -> bool) -> Self {
        let held = Self::declarations(instances, includes);
        let databases = held.filter_map(|(instance, share, _)| Some((share.owner.clone(), (instance.clone(), SchemaInput::Applied(applied(state, &share.owner)?.to_owned())))));
        Self { databases: databases.collect(), unread: BTreeSet::new() }
    }

    pub(crate) fn is_unread(&self, owner: &Address) -> bool { self.unread.contains(owner) }

    pub(crate) fn first(&self) -> impl Iterator<Item = (&Address, ResourceObservation)> { self.databases.iter().map(|(owner, (_, input))| (owner, ResourceObservation::absent(input.first()))) }

    pub(crate) fn review(&mut self, mut reviewed: impl FnMut(&Address) -> Result<Option<Reviewed>, DeploymentError>) -> Result<(), DeploymentError> {
        self.databases
            .iter_mut()
            .filter_map(|(owner, (_, input))| match input {
                SchemaInput::Captured(captured) => Some((owner, captured)),
                SchemaInput::Applied(_) => None,
            })
            .try_for_each(|(owner, captured)| reviewed(owner).map(|reviewed| captured.reviewed = reviewed))
    }

    pub(crate) fn without_files(&self) -> Self {
        let databases = self.databases.iter().filter_map(|(owner, (instance, input))| match input {
            SchemaInput::Captured(CapturedSchema { source, .. }) =>
                Some((owner.clone(), (instance.clone(), SchemaInput::Captured(CapturedSchema { files: Arc::default(), source: source.clone(), reviewed: None })))),
            SchemaInput::Applied(_) => None,
        });
        Self { databases: databases.collect(), unread: self.unread.clone() }
    }

    pub(crate) fn digests(&self) -> impl Iterator<Item = Schema> {
        self.databases.iter().map(|(owner, (instance, input))| Schema { instance: instance.clone(), owner: owner.clone(), digest: input.digest() })
    }

    pub(crate) fn folders(&self) -> BTreeMap<PathBuf, Arc<BTreeMap<PathBuf, Vec<u8>>>> {
        let captured = self.databases.values().filter_map(|(_, input)| match input {
            SchemaInput::Captured(captured) => Some((captured.source.folder.to_path_buf(), Arc::clone(&captured.files))),
            SchemaInput::Applied(_) => None,
        });
        captured.collect()
    }

    pub(crate) fn get(&self, instance: &Name, owner: &Address, structure: &Structure) -> Option<&SchemaInput> {
        let (held, input) = self.databases.get(owner)?;
        (held == instance && !matches!(input, SchemaInput::Captured(captured) if captured.source != *structure)).then_some(input)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn effects(Comparison { changes, locks, .. }: &Comparison) -> (Interruption, DataEffect, Value) {
    let waiting = |lock: &Lock| if lock.reads && lock.work != Work::Definition { Interruption::Service } else { Interruption::Queries };
    let interruption = locks.as_ref().map_or(Interruption::Unknown, |locks| locks.iter().map(waiting).max().unwrap_or(Interruption::None));
    let losses = changes.hazards.iter().filter_map(|hazard| match hazard.kind {
        HazardKind::ExposeRows => None,
        HazardKind::AlterColumnType | HazardKind::RestartSequence => Some(DataEffect::Rewritten),
        HazardKind::DropSchema | HazardKind::DropTable | HazardKind::DropColumn | HazardKind::DropSequence | HazardKind::DropType => Some(DataEffect::Deleted),
    });
    let rewrites = locks.iter().flatten().filter(|lock| lock.work == Work::Rewrite).map(|_| DataEffect::Rewritten);
    let data = losses.chain(rewrites).max_by_key(|effect| *effect == DataEffect::Deleted).unwrap_or(DataEffect::Retained);
    let locks = locks.as_ref().map_or_else(|reason| json!({ "unresolved": reason }), |locks| json!(locks));
    (interruption, data, json!({ "steps": changes.steps, "hazards": changes.hazards, "source": changes.source, "target": changes.target, "locks": locks }))
}

pub(crate) fn may_lose(structure: &Structure) -> bool { structure.allow.iter().any(|hazard| *hazard != HazardKind::ExposeRows) }

pub(crate) fn applied<'state>(state: &'state Snapshot, database: &Address) -> Option<&'state str> { state.record(database)?.current.as_ref()?.work.get("schema")?.as_str() }
