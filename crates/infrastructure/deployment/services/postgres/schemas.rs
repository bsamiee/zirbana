use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::{StreamExt, stream};
use itertools::Itertools;
use serde_json::{Value, json};
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana::resource::postgres::{SchemaRisk, Structure};
use zirbana_placement::services::{Instance, ShareKind};
use zirbana_postgres::schema::changes::HazardKind;
use zirbana_postgres::schema::{Declaration, Desired, read};
use zirbana_provisioning::graph::{DataEffect, Interruption};

use crate::DeploymentError;
use crate::changes::{Live, Standing};
use crate::report::Schema;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct CapturedSchema {
    files: Arc<BTreeMap<PathBuf, Vec<u8>>>,
    source: Structure,
    allowed_hazards: BTreeSet<HazardKind>,
}

impl CapturedSchema {
    pub(crate) fn new(files: Arc<BTreeMap<PathBuf, Vec<u8>>>, structure: &Structure) -> Self {
        let allowed_hazards = structure.allow.iter().map(|risk| match risk {
            SchemaRisk::DropSchema => HazardKind::DropSchema,
            SchemaRisk::DropTable => HazardKind::DropTable,
            SchemaRisk::DropColumn => HazardKind::DropColumn,
            SchemaRisk::DropSequence => HazardKind::DropSequence,
            SchemaRisk::DropType => HazardKind::DropType,
            SchemaRisk::AlterColumnType => HazardKind::AlterColumnType,
            SchemaRisk::RestartSequence => HazardKind::RestartSequence,
            SchemaRisk::ExposeRows => HazardKind::ExposeRows,
        });
        Self { files, source: structure.clone(), allowed_hazards: allowed_hazards.collect() }
    }

    pub(crate) fn declared(&self) -> Declaration<'_> { Declaration { files: &self.files, allowed_hazards: &self.allowed_hazards, lock_timeout: self.source.lock_timeout.into() } }
}

#[derive(Debug, Clone)]
pub(crate) enum SchemaInput {
    Captured(Arc<CapturedSchema>),
    Applied(Arc<str>),
}

impl SchemaInput {
    pub(crate) fn desired(&self) -> Desired<'_> {
        match self {
            Self::Captured(captured) => captured.declared().into(),
            Self::Applied(digest) => Desired::Applied(digest),
        }
    }

    pub(crate) fn first(&self) -> Value {
        match self {
            Self::Captured(captured) => json!({ "schema": { "first": captured.declared().ordered().filter_map(Result::ok).map(|(path, _)| path).collect::<Vec<_>>() } }),
            Self::Applied(_) => Value::Null,
        }
    }

    pub(crate) fn may_lose(&self) -> bool { if let Self::Captured(captured) = self { captured.allowed_hazards.iter().any(|hazard| *hazard != HazardKind::ExposeRows) } else { false } }

    fn digest(&self) -> String {
        match self {
            Self::Captured(captured) => captured.declared().digest(),
            Self::Applied(digest) => digest.to_string(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct SchemaInputs(BTreeMap<Name, BTreeMap<Address, SchemaInput>>);

impl SchemaInputs {
    pub(crate) async fn capture<'placement, P: 'placement>(
        root: &Path,
        instances: impl IntoIterator<Item = &'placement Instance<P>>,
        bound: NonZero<usize>,
    ) -> (Self, Vec<(Address, DeploymentError)>) {
        let users = instances
            .into_iter()
            .flat_map(|instance| {
                instance.shares.iter().filter_map(move |share| match &share.kind {
                    ShareKind::Database { structure: Some(sql), .. } => Some((instance.name(), &share.owner, sql)),
                    _ => None,
                })
            })
            .collect::<Vec<_>>();
        let folders = users.iter().map(|&(_, _, sql)| &*sql.folder).collect::<BTreeSet<_>>();
        let (files, failed): (BTreeMap<_, _>, Vec<_>) = stream::iter(folders)
            .map(async |folder| read(&root.join(folder)).await.map(|files| (folder, Arc::new(files))).map_err(|error| (folder, Arc::new(error))))
            .buffered(bound.get())
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .partition_result();
        let inputs = users.iter().filter_map(|&(instance, owner, sql)| {
            let files = Arc::clone(files.get(&*sql.folder)?);
            Some((instance.clone(), [(owner.clone(), SchemaInput::Captured(Arc::new(CapturedSchema::new(files, sql))))]))
        });
        let failed = failed.into_iter().flat_map(|(folder, error)| {
            let owners = users.iter().filter(move |(_, _, sql)| &*sql.folder == folder);
            owners.map(move |(_, owner, _)| ((*owner).clone(), Arc::clone(&error).into()))
        });
        (Self(zirbana::errors::grouped(inputs)), failed.collect())
    }

    pub(crate) fn applied<'placement, P: 'placement>(instances: impl IntoIterator<Item = &'placement Instance<P>>, state: &Snapshot) -> Self {
        let held = instances.into_iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance.name(), &share.owner)));
        Self(zirbana::errors::grouped(held.filter_map(|(instance, owner)| Some((instance.clone(), [(owner.clone(), SchemaInput::Applied(applied(state, owner)?.into()))])))))
    }

    pub(crate) fn first(&self) -> impl Iterator<Item = (&Address, Live)> {
        let effects = (Interruption::None, DataEffect::None);
        self.0.values().flatten().map(move |(owner, input)| (owner, Live { standing: Standing::Absent, effects, shown: input.first() }))
    }

    pub(crate) fn digests(&self) -> impl Iterator<Item = Schema> {
        self.0.iter().flat_map(|(instance, shares)| shares.iter().map(move |(owner, input)| Schema { instance: instance.clone(), owner: owner.clone(), digest: input.digest() }))
    }

    pub(crate) fn folders(&self) -> BTreeMap<PathBuf, Arc<BTreeMap<PathBuf, Vec<u8>>>> {
        let captured = self.0.values().flat_map(BTreeMap::values).filter_map(|input| match input {
            SchemaInput::Captured(captured) => Some((captured.source.folder.to_path_buf(), Arc::clone(&captured.files))),
            SchemaInput::Applied(_) => None,
        });
        captured.collect()
    }

    pub(crate) fn get(&self, instance: &Name, owner: &Address, structure: &Structure) -> Option<SchemaInput> {
        let is_current = |input: &&SchemaInput| if let SchemaInput::Captured(captured) = input { captured.source == *structure } else { true };
        self.0.get(instance)?.get(owner).filter(is_current).cloned()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn applied<'state>(state: &'state Snapshot, database: &Address) -> Option<&'state str> { state.record(database)?.standing.as_ref()?.work.get("schema")?.as_str() }
