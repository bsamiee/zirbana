use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use jiff::Timestamp;
use zirbana::project::Document;
use zirbana::reference::Address;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_provisioning::execution::Step;

use super::data::Captured;
use super::{copies, data, sanitized};
use crate::DeploymentError;
use crate::application::task::await_data;
use crate::host::Run;
use crate::operator::Operator;
use crate::plan::Original;
use crate::state::Claim;
use crate::state::copies::{CopiedResource, DataCopy, PublishedCopy};
use crate::state::work::Infrastructure;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn await_copy(document: &Document, original: Option<Original<'_>>, copies: &BTreeMap<Address, CopiedResource>, claim: &Claim) -> Result<(), DeploymentError> {
    let switching = claim.update(|state| {
        if let (Some(DataCopy::Published(published)), Some(Original { schedules, .. })) = (&mut state.copy, original) {
            published.schedules = schedules.then(|| published.schedules.unwrap_or_else(Timestamp::now));
        }
        Ok::<_, DeploymentError>(())
    });
    switching.await?;
    await_data(document, claim, copies.keys().cloned().collect()).await
}

pub(crate) async fn fill(
    (run, operator, claim): (&Run, &Operator<'_>, &Claim),
    original: Option<Original<'_>>,
    instances: &[Instance<Hosting>],
    step: &Step<'_, Infrastructure, DeploymentError>,
    create: impl AsyncFnOnce(&BTreeSet<Address>) -> Result<(), DeploymentError>,
) -> Result<(), DeploymentError> {
    copies::settle(run, operator, claim).await?;
    let awaited = claim.state().awaited().clone();
    if awaited.is_empty() {
        return Ok(());
    }
    let original = original.ok_or(DeploymentError::Unresolved("environment whose data this preview starts from"))?;
    let branched = claim.state().branched_copies().into_iter().filter(|(owner, _)| awaited.contains(owner)).collect::<BTreeMap<_, _>>();
    let loaded = awaited.into_iter().filter(|owner| !branched.contains_key(owner)).collect::<BTreeSet<_>>();
    step.admit().await?;
    let loading = (!loaded.is_empty()).then(async || {
        create(&loaded).await?;
        sanitized::newest(run, original.document, original.environment, operator.host, &loaded).await
    });
    let archives = OptionFuture::from(loading).await.transpose()?.unwrap_or_default();
    await_data(operator.document, claim, branched.keys().chain(archives.iter().map(|(owner, ..)| owner)).cloned().collect()).await?;
    let resources = archives.iter().map(|(owner, archive, Captured { at, .. })| (owner.clone(), original.copied(*archive, *at))).chain(branched).collect();
    let published = PublishedCopy { resources, schedules: original.schedules.then(Timestamp::now), expires: None };
    let mut declared = data::resources(operator.document, instances, []);
    let copied = archives.into_iter().filter_map(|(owner, _, captured)| Some((declared.remove(&owner)?, captured))).collect();
    step.admit().await?;
    Box::pin(copies::load(run, operator, claim, copied, published)).await.map(drop)
}
