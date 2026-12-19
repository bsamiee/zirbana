use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::{io, slice};

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use zirbana_deployment::{DriverError, applied};
use zirbana_docker::{Docker, Formed, Label, PartLifetime, Project, changed, fronts, observe_daemon, observe_project, parts, planned, project, published};
use zirbana_document::postgres::{Extension, Installation};
use zirbana_document::{Category, Member, Name, ServiceMode, form};
use zirbana_image::{Image, acquire, select_acquisitions};
use zirbana_shares::traefik::fronted;
use zirbana_state::{CredentialKind, CredentialRequest, Record, StateError, assign_ports, draw_credentials, draw_secrets, update};

use crate::support::{Cleanup, local_docker, unique};

pub(crate) struct Started {
    pub(crate) docker: Docker,
    pub(crate) project: Project,
    pub(crate) backend: Name,
    pub(crate) record: Record,
    pub(crate) cleanup: Cleanup,
    _store: tempfile::TempDir,
}

pub(crate) async fn begun<'request>(
    case: &str,
    requests: impl IntoIterator<Item = (&'request str, &'request BTreeSet<Extension>)>,
    asks: Vec<(String, CredentialKind)>,
) -> Result<Started, Box<dyn Error>> {
    const BOUND: NonZero<usize> = NonZero::new(2).unwrap();
    let (docker, store) = (local_docker().await?, tempfile::tempdir()?);
    let (backend, instance, (category, member)) = (Name::try_new(unique(case))?, Name::try_new("postgres")?, (Category::RelationalDatabase, Member::Postgres));
    let project = project(&backend, &Name::try_new("local").map_err(io::Error::other)?);
    let cleanup = Cleanup::labelled(&docker, Label::Project, project.to_string(), None);
    let seen = observe_project(&docker, &project, BOUND).await.map_err(|errors| io::Error::other(format!("Docker observation failed: {errors:?}")))?;
    let (names, publishing) = (seen.volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>(), published(&seen.containers));
    let stated = form(category, member).ok_or_else(|| io::Error::other("the catalog gives PostgreSQL no machine form"))?;
    let (owned, volume) = (instance.clone(), format!("zirbana.{backend}.local.{instance}"));
    let (record, ()) = update(store.path(), &backend, move |record| {
        let drawn =
            draw_secrets(record, &[CredentialRequest { instance: owned.clone(), volume: Some(volume.as_str()), secrets: stated.secrets() }], &names, UnwrapErr(SysRng)).map_err(StateError::Lost)?;
        let secrets = drawn.instances.get(&owned).map(|drew| &drew.secrets).ok_or_else(|| io::Error::other("the store drew no record of the instance"))?;
        let units = stated.services(&owned, ServiceMode::Deployed, secrets).map_err(|missing| io::Error::other(format!("the store drew no secret the member reads: {missing:?}")))?;
        let ports = units.iter().map(|unit| (&owned, unit.port)).collect::<Vec<_>>();
        let asked = asks.iter().map(|(name, kind)| (name.as_str(), *kind));
        Ok((draw_credentials(assign_ports(drawn, ports, &publishing, &BTreeSet::new())?.0, &owned, asked, UnwrapErr(SysRng)), ()))
    })
    .await?;
    let kept = record.instances.get(&instance).ok_or_else(|| io::Error::other("the store kept no record of the instance"))?;
    let installation = Installation::requested(requests).map_err(io::Error::other)?;
    let mut formed = stated.services(&instance, ServiceMode::Deployed, &kept.secrets).map_err(|missing| io::Error::other(format!("the store kept no secret the member reads: {missing:?}")))?;
    let daemon = observe_daemon(&docker).await?;
    installation.configure(formed.first_mut(), &BTreeMap::new()).map_err(io::Error::other)?;
    let pinned = Image::resolve(installation.image());
    let formed = vec![Formed { instance: instance.clone(), image: pinned.selector(), category, member, services: formed, ports: &kept.ports }];
    let (flags, upload) = fronted(&fronts(&formed)?)?;
    let part = parts(&project, formed, &[], &daemon, &flags, &upload, PartLifetime::Durable)
        .map_err(|errors| io::Error::other(format!("PostgreSQL part could not form: {errors:?}")))?
        .into_iter()
        .next()
        .ok_or_else(|| io::Error::other("`parts` gave no machine of the one part"))?;
    let steps = planned(&project, &[], slice::from_ref(&part), &seen)?;
    let applying =
        applied::<_, _, DriverError>(async |pulled| acquire(&docker, &pulled).await, async |change| Box::pin(changed(&docker, change)).await, BOUND, select_acquisitions(&steps, [&pinned]), steps);
    Box::pin(applying).await.map_err(|errors| io::Error::other(format!("PostgreSQL setup failed: {errors:?}")))?;
    Ok(Started { docker, project, backend, record, cleanup, _store: store })
}
