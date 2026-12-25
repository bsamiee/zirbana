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
use zirbana_postgres::schema::{Declaration, read};
use zirbana_provisioning::graph::{DataEffect, Interruption};

use crate::DeploymentError;
use crate::changes::{Live, Standing};
use crate::report::Schema;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct SchemaInput {
    files: Arc<BTreeMap<PathBuf, Vec<u8>>>,
    source: Structure,
    allowed_hazards: BTreeSet<HazardKind>,
}

impl SchemaInput {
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

    pub(crate) fn first(&self) -> Value { json!({ "schema": { "first": self.declared().ordered().filter_map(Result::ok).map(|(path, _)| path).collect::<Vec<_>>() } }) }

    pub(crate) fn declared(&self) -> Declaration<'_> { Declaration { files: &self.files, allowed_hazards: &self.allowed_hazards, lock_timeout: self.source.lock_timeout.into() } }
}

#[derive(Debug)]
pub(crate) struct SchemaInputs(BTreeMap<Name, BTreeMap<Address, Arc<SchemaInput>>>);

impl SchemaInputs {
    pub(crate) async fn capture<'placement, P: 'placement>(
        root: &Path,
        instances: impl IntoIterator<Item = &'placement Instance<P>>,
        bound: NonZero<usize>,
    ) -> (Self, Vec<(Address, DeploymentError)>) {
        let requested = instances
            .into_iter()
            .flat_map(|instance| {
                instance.shares.iter().filter_map(move |share| match &share.kind {
                    ShareKind::Database { structure: Some(sql), .. } => Some((instance.name(), &share.owner, sql)),
                    _ => None,
                })
            })
            .collect::<Vec<_>>();
        let folders = requested.iter().map(|&(_, _, sql)| sql.folder.as_path()).collect::<BTreeSet<_>>();
        let (files, failed): (BTreeMap<_, _>, Vec<_>) = stream::iter(folders)
            .map(async |folder| read(&root.join(folder)).await.map(|files| (folder, Arc::new(files))).map_err(|error| (folder, DeploymentError::from(error))))
            .buffered(bound.get())
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .partition_result();
        let users = requested.clone();
        let inputs = requested.into_iter().filter_map(|(instance, owner, sql)| {
            let files = Arc::clone(files.get(sql.folder.as_path())?);
            Some((instance.clone(), [(owner.clone(), Arc::new(SchemaInput::new(files, sql)))]))
        });
        let failed = failed.into_iter().filter_map(|(folder, error)| {
            let mut owners = users.iter().filter(|(_, _, sql)| sql.folder.as_path() == folder).map(|(_, owner, _)| (*owner).clone());
            let first = owners.next()?;
            let others = owners.map(|owner| (owner, DeploymentError::Reported(std::error::Report::new(&error).to_string()))).collect::<Vec<_>>();
            Some(core::iter::once((first, error)).chain(others))
        });
        (Self(zirbana::errors::grouped(inputs)), failed.flatten().collect())
    }

    pub(crate) fn digests(&self) -> impl Iterator<Item = Schema> {
        self.0.iter().flat_map(|(instance, shares)| shares.iter().map(move |(owner, input)| Schema { instance: instance.clone(), owner: owner.clone(), digest: input.declared().approval_digest() }))
    }

    pub(crate) fn first(&self) -> impl Iterator<Item = (&Address, Live)> {
        let effects = (Interruption::None, DataEffect::None);
        self.0.values().flatten().map(move |(owner, input)| (owner, Live { standing: Standing::Absent, effects, shown: input.first() }))
    }

    pub(crate) fn get(&self, instance: &Name, owner: &Address, structure: &Structure) -> Option<Arc<SchemaInput>> {
        self.0.get(instance)?.get(owner).filter(|input| &input.source == structure).cloned()
    }
}
