use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::PathBuf;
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
use zirbana_postgres::schema::{Declaration, Desired, Reviewed};

use crate::{DeploymentError, changes::ResourceObservation, report::Schema, state::Snapshot};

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

    pub(crate) fn may_lose(&self) -> bool { matches!(self, Self::Captured(captured) if captured.source.allow.iter().any(|hazard| *hazard != HazardKind::ExposeRows)) }

    fn digest(&self) -> String {
        match self {
            Self::Captured(captured) => captured.declared().digest(),
            Self::Applied(digest) => digest.clone(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct SchemaInputs(BTreeMap<Address, (Name, SchemaInput)>);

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
            if let Some((held, _)) = self.0.get_mut(&share.owner) {
                held.clone_from(instance);
            }
        }
    }

    pub(crate) async fn capture<'placement, P: 'placement>(
        host: &crate::host::Host,
        instances: impl IntoIterator<Item = &'placement Instance<P>>,
        bound: NonZero<usize>,
        includes: impl Fn(&Address) -> bool,
    ) -> (Self, Vec<(Address, DeploymentError)>) {
        let declarations = Self::declarations(instances, includes).map(|user @ (_, _, sql)| (&*sql.folder, [user]));
        let reading = stream::iter(grouped::<_, _, Vec<_>>(declarations)).map(async |(folder, users)| (host.read_sql(folder).await.map_err(Arc::new), users));
        let folders = reading.buffered(bound.get()).collect::<Vec<_>>().await;
        let (inputs, failed) = folders.iter().flat_map(|(read, users)| users.iter().map(move |&user| (read, user))).partition_map(|(read, (instance, share, sql))| {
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
        (Self(inputs), failed)
    }

    pub(crate) fn applied<'placement, P: 'placement>(instances: impl IntoIterator<Item = &'placement Instance<P>>, state: &Snapshot, includes: impl Fn(&Address) -> bool) -> Self {
        let held = Self::declarations(instances, includes);
        Self(held.filter_map(|(instance, share, _)| Some((share.owner.clone(), (instance.clone(), SchemaInput::Applied(applied(state, &share.owner)?.to_owned()))))).collect())
    }

    pub(crate) fn first(&self) -> impl Iterator<Item = (&Address, ResourceObservation)> { self.0.iter().map(|(owner, (_, input))| (owner, ResourceObservation::absent(input.first()))) }

    pub(crate) fn review(&mut self, mut reviewed: impl FnMut(&Address) -> Result<Option<Reviewed>, DeploymentError>) -> Result<(), DeploymentError> {
        self.0
            .iter_mut()
            .filter_map(|(owner, (_, input))| match input {
                SchemaInput::Captured(captured) => Some((owner, captured)),
                SchemaInput::Applied(_) => None,
            })
            .try_for_each(|(owner, captured)| reviewed(owner).map(|reviewed| captured.reviewed = reviewed))
    }

    pub(crate) fn digests(&self) -> impl Iterator<Item = Schema> { self.0.iter().map(|(owner, (instance, input))| Schema { instance: instance.clone(), owner: owner.clone(), digest: input.digest() }) }

    pub(crate) fn folders(&self) -> BTreeMap<PathBuf, Arc<BTreeMap<PathBuf, Vec<u8>>>> {
        let captured = self.0.values().filter_map(|(_, input)| match input {
            SchemaInput::Captured(captured) => Some((captured.source.folder.to_path_buf(), Arc::clone(&captured.files))),
            SchemaInput::Applied(_) => None,
        });
        captured.collect()
    }

    pub(crate) fn get(&self, instance: &Name, owner: &Address, structure: &Structure) -> Option<&SchemaInput> {
        let (held, input) = self.0.get(owner)?;
        (held == instance && !matches!(input, SchemaInput::Captured(captured) if captured.source != *structure)).then_some(input)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn applied<'state>(state: &'state Snapshot, database: &Address) -> Option<&'state str> { state.record(database)?.standing.as_ref()?.work.get("schema")?.as_str() }
