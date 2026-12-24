use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::{StreamExt, stream};
use itertools::Itertools;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana::resource::postgres::{SchemaRisk, Structure};
use zirbana_placement::catalog::Generated;
use zirbana_placement::services::{Instance, ShareKind};
use zirbana_postgres::schema::definition::{DeclaredSchema, read};
use zirbana_postgres::schema::hazards::{HazardKind, SchemaPlan};
use zirbana_postgres::schema::{self, InterruptedApply, PlanRequest};
use zirbana_postgres::tools::ToolSession;

use super::queues::SCHEMA;
use super::tools::{HelperMode, PostgresTools, with_helper};
use crate::DeploymentError;
use crate::record::draw;
use crate::services::ServiceTarget;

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
        });
        Self { files, source: structure.clone(), allowed_hazards: allowed_hazards.collect() }
    }

    pub(super) fn declared(&self) -> DeclaredSchema<'_> { DeclaredSchema { files: &self.files, allowed_hazards: &self.allowed_hazards, lock_timeout: self.source.lock_timeout.into() } }
}

#[derive(Debug)]
pub(crate) struct SchemaInputs(BTreeMap<Name, BTreeMap<Address, Arc<SchemaInput>>>);

impl SchemaInputs {
    pub(crate) async fn capture<'placement, P: 'placement>(root: &Path, instances: impl IntoIterator<Item = &'placement Instance<P>>, bound: NonZero<usize>) -> (Self, Vec<DeploymentError>) {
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
            .map(async |folder| read(&root.join(folder)).await.map(|files| (folder, Arc::new(files))).map_err(DeploymentError::from))
            .buffered(bound.get())
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .partition_result();
        let inputs = requested.into_iter().filter_map(|(instance, owner, sql)| {
            let files = Arc::clone(files.get(sql.folder.as_path())?);
            Some((instance.clone(), [(owner.clone(), Arc::new(SchemaInput::new(files, sql)))]))
        });
        (Self(zirbana::errors::grouped(inputs)), failed)
    }

    pub(crate) fn digests(&self) -> impl Iterator<Item = (&Name, &Address, String)> {
        self.0.iter().flat_map(|(instance, shares)| shares.iter().map(move |(owner, input)| (instance, owner, input.declared().approval_digest())))
    }

    pub(crate) fn get(&self, instance: &Name, owner: &Address, structure: &Structure) -> Option<Arc<SchemaInput>> {
        self.0.get(instance)?.get(owner).filter(|input| &input.source == structure).cloned()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn with_plan<T>(
    target: ServiceTarget<'_>,
    (database, owner): (&str, &str),
    administrator: &SecretString,
    (files, allowed_hazards): (&[(PathBuf, Vec<u8>)], &BTreeSet<HazardKind>),
    run: impl AsyncFnOnce(PostgresTools<'_>, Vec<SchemaPlan>) -> Result<T, DeploymentError>,
) -> Result<T, DeploymentError> {
    let [secret, fence] = [(); 2].map(|()| draw(Generated::Password, &mut UnwrapErr(SysRng)));
    with_helper(target, HelperMode::Shadow { password: &secret, database }, async |helper| {
        let live = helper.administrator(target.stored.name.as_ref(), database, administrator);
        let scratch = helper.administrator("127.0.0.1", database, &secret);
        let plans = schema::plan(live, scratch, PlanRequest { owner, files, allowed_hazards, reserved_schemas: &[SCHEMA], fence: &fence }).await?;
        run(helper, plans).await
    })
    .await
}

pub(super) async fn apply(
    target: ServiceTarget<'_>,
    (database, owner): (&str, &str),
    (administrator, password): (&SecretString, &SecretString),
    comparison: &schema::Comparison,
    lock_timeout: Duration,
) -> Result<(), DeploymentError> {
    let execute = async |helper: PostgresTools<'_>, plans: &[SchemaPlan]| {
        let session = ToolSession { user: owner, ..helper.administrator(target.stored.name.as_ref(), database, password) };
        schema::apply(session, plans, lock_timeout, &[SCHEMA]).await.map_err(|InterruptedApply { schema, completed, source }| DeploymentError::SchemaApply {
            database: database.to_owned(),
            schema,
            completed,
            source: Box::new(source),
        })
    };
    match comparison {
        schema::Comparison::Planned(plans) if plans.iter().any(SchemaPlan::is_executable) => Box::pin(with_helper(target, HelperMode::SchemaApply, async |helper| execute(helper, plans).await)).await,
        schema::Comparison::Planned(_) => Ok(()),
        schema::Comparison::Deferred { files, allowed_hazards } =>
            Box::pin(with_plan(target, (database, owner), administrator, (files, allowed_hazards), async |helper, plans| execute(helper, &plans).await)).await,
    }
}
