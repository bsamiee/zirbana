use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use serde_json::{Value, json};
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana::resource::postgres::Structure;
use zirbana_placement::services::{Instance, ShareKind};
use zirbana_postgres::hazards::HazardKind;
use zirbana_postgres::schema::{Declaration, Desired, read};

use crate::DeploymentError;
use crate::changes::Live;
use crate::report::Schema;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct CapturedSchema {
    pub(crate) files: Arc<BTreeMap<PathBuf, Vec<u8>>>,
    pub(crate) source: Structure,
}

impl CapturedSchema {
    pub(crate) fn declared(&self) -> Declaration<'_> { Declaration { files: &self.files, allowed_hazards: &self.source.allow, lock_timeout: self.source.lock_timeout.into() } }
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

    pub(crate) fn first(&self) -> Value {
        match self {
            Self::Captured(captured) => json!({ "schema": { "first": captured.declared().ordered().filter_map(Result::ok).map(|(path, _)| path).collect::<Vec<_>>() } }),
            Self::Applied(_) => Value::Null,
        }
    }

    pub(crate) fn may_lose(&self) -> bool { matches!(self, Self::Captured(captured) if captured.source.allow.iter().any(|hazard| *hazard != HazardKind::ExposeRows)) }

    fn digest(&self) -> String {
        match self {
            Self::Captured(captured) => captured.declared().digest(),
            Self::Applied(digest) => digest.clone(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct SchemaInputs(BTreeMap<(Name, Address), SchemaInput>);

impl SchemaInputs {
    pub(crate) async fn capture<'placement, P: 'placement>(
        root: &Path,
        instances: impl IntoIterator<Item = &'placement Instance<P>>,
        bound: NonZero<usize>,
    ) -> (Self, Vec<(Address, DeploymentError)>) {
        let users = instances.into_iter().flat_map(|instance| {
            instance.shares.iter().filter_map(move |share| match &share.kind {
                ShareKind::Database { structure: Some(sql), .. } => Some((instance.name(), &share.owner, sql)),
                _ => None,
            })
        });
        let users = users.collect::<Vec<_>>();
        let wanted = users.iter().map(|(.., sql)| &*sql.folder).collect::<BTreeSet<_>>();
        let reading = stream::iter(wanted).map(async |folder| (folder, read(&root.join(folder)).await.map(Arc::new).map_err(Arc::new)));
        let folders = reading.buffered(bound.get()).collect::<BTreeMap<_, _>>().await;
        let (inputs, failed) = users.into_iter().filter_map(|user| Some((folders.get(&*user.2.folder)?, user))).partition_map(|(read, (instance, owner, sql))| match read {
            Ok(files) => Either::Left(((instance.clone(), owner.clone()), SchemaInput::Captured(CapturedSchema { files: Arc::clone(files), source: sql.clone() }))),
            Err(error) => Either::Right((owner.clone(), Arc::clone(error).into())),
        });
        (Self(inputs), failed)
    }

    pub(crate) fn applied<'placement, P: 'placement>(instances: impl IntoIterator<Item = &'placement Instance<P>>, state: &Snapshot) -> Self {
        let held = instances.into_iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance.name(), &share.owner)));
        Self(held.filter_map(|(instance, owner)| Some(((instance.clone(), owner.clone()), SchemaInput::Applied(applied(state, owner)?.to_owned())))).collect())
    }

    pub(crate) fn first(&self) -> impl Iterator<Item = (&Address, Live)> { self.0.iter().map(|((_, owner), input)| (owner, Live::ordered(input.first()))) }

    pub(crate) fn digests(&self) -> impl Iterator<Item = Schema> {
        self.0.iter().map(|((instance, owner), input)| Schema { instance: instance.clone(), owner: owner.clone(), digest: input.digest() })
    }

    pub(crate) fn get(&self, instance: &Name, owner: &Address, structure: &Structure) -> Option<&SchemaInput> {
        self.0.get(&(instance.clone(), owner.clone())).filter(|input| !matches!(input, SchemaInput::Captured(captured) if captured.source != *structure))
    }

    pub(crate) fn folders(&self) -> BTreeMap<PathBuf, Arc<BTreeMap<PathBuf, Vec<u8>>>> {
        let captured = self.0.values().flat_map(BTreeMap::values).filter_map(|input| match input {
            SchemaInput::Captured(captured) => Some((captured.source.folder.to_path_buf(), Arc::clone(&captured.files))),
            SchemaInput::Applied(_) => None,
        });
        captured.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn applied<'state>(state: &'state Snapshot, database: &Address) -> Option<&'state str> { state.record(database)?.standing.as_ref()?.work.get("schema")?.as_str() }
