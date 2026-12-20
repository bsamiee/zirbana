use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::{io, slice};

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{Connection, PgConnection};
use zirbana_deployment::error::DriverError;
use zirbana_deployment::execution::apply_containers;
use zirbana_docker::container::{Formed, PartLifetime, fronts, parts, published};
use zirbana_docker::endpoint::{Docker, observe_daemon};
use zirbana_docker::project::{Label, Project, project};
use zirbana_docker::rollout::{changed, observe_project, planned};
use zirbana_document::catalog::postgres::installation::Installation;
use zirbana_document::catalog::postgres::{EngineRole, Extension, POOLER_PORT, PORT, engine_role};
use zirbana_document::catalog::{Member, ServiceMode, form};
use zirbana_document::category::Category;
use zirbana_document::names::Name;
use zirbana_document::secret::Generated;
use zirbana_image::acquisition::{Image, acquire, select_acquisitions};
use zirbana_shares::error::SharesError;
use zirbana_shares::postgres::server::Address;
use zirbana_shares::traefik::fronted;
use zirbana_state::error::StateError;
use zirbana_state::file::update;
use zirbana_state::record::{CredentialKind, CredentialRequest, Instance, ShareCredentials, assign_ports, draw_credentials, draw_secrets};

use crate::support::cleanup::Cleanup;
use crate::support::endpoint::local_docker;
use crate::support::unique;

pub(crate) struct Started {
    pub(crate) docker: Docker,
    pub(crate) project: Project,
    pub(crate) backend: Name,
    pub(crate) instance: Name,
    pub(crate) held: Instance,
    pub(crate) cleanup: Cleanup,
}

impl Started {
    pub(crate) fn address(&self) -> Result<Address<'_>, SharesError> {
        let port = |number| self.held.ports.get(&number).copied().ok_or_else(|| SharesError::Unported { instance: self.instance.clone(), port: number });
        let password = self.held.secrets.get(&Generated::Password).ok_or_else(|| SharesError::Unkept { instance: self.instance.clone(), word: Generated::Password })?;
        Ok(Address { server: port(PORT)?, pooler: port(POOLER_PORT)?, password })
    }

    pub(crate) fn credential(&self, role: &str) -> Result<&SecretString, SharesError> {
        let password = match self.held.shares.get(role) {
            Some(ShareCredentials::Login { password } | ShareCredentials::Migrated { password, .. }) => Some(password),
            Some(ShareCredentials::Key { .. }) => None,
            None => self.held.shares.iter().find_map(|(database, kept)| match kept {
                ShareCredentials::Migrated { migrator, .. } if engine_role(database, EngineRole::Migrator) == role => Some(migrator),
                _ => None,
            }),
        };
        password.ok_or_else(|| SharesError::Keyless { instance: self.instance.clone(), share: role.to_owned(), word: Generated::Password })
    }
}

pub(crate) fn options(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> PgConnectOptions {
    PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(port.get()).username(role).password(password.expose_secret()).database(database).ssl_mode(PgSslMode::Disable)
}

pub(crate) async fn login(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> Result<PgConnection, sqlx::Error> {
    PgConnection::connect_with(&options(port, role, password, database)).await
}

pub(crate) fn sqlstate<T>(outcome: Result<T, sqlx::Error>) -> Result<Option<String>, sqlx::Error> {
    match outcome {
        Ok(_) => Ok(None),
        Err(sqlx::Error::Database(answer)) => Ok(answer.code().map(std::borrow::Cow::into_owned)),
        Err(other) => Err(other),
    }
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
    let (mut record, ()) = update(store.path(), &backend, move |record| {
        let drawn =
            draw_secrets(record, &[CredentialRequest { instance: owned.clone(), volume: Some(volume.as_str()), secrets: stated.secrets() }], &names, UnwrapErr(SysRng)).map_err(StateError::Lost)?;
        let secrets = drawn.instances.get(&owned).map(|drew| &drew.secrets).ok_or_else(|| io::Error::other("the store drew no record of the instance"))?;
        let units = stated.services(&owned, ServiceMode::Deployed, secrets).map_err(|missing| io::Error::other(format!("the store drew no secret the member reads: {missing:?}")))?;
        let ports = units.iter().map(|unit| (&owned, unit.port)).collect::<Vec<_>>();
        let asked = asks.iter().map(|(name, kind)| (name.as_str(), *kind));
        Ok((draw_credentials(assign_ports(drawn, ports, &publishing, &BTreeSet::new())?.0, &owned, asked, UnwrapErr(SysRng)), ()))
    })
    .await?;
    let kept = record.instances.remove(&instance).ok_or_else(|| io::Error::other("the store kept no record of the instance"))?;
    let installation = Installation::requested(requests).map_err(io::Error::other)?;
    let mut formed = stated.services(&instance, ServiceMode::Deployed, &kept.secrets).map_err(|missing| io::Error::other(format!("the store kept no secret the member reads: {missing:?}")))?;
    let daemon = observe_daemon(&docker).await?;
    installation.configure(formed.first_mut(), &BTreeMap::new()).map_err(io::Error::other)?;
    let pinned = Image::resolve(installation.image());
    let formed = vec![Formed { instance: instance.clone(), image: pinned.selector(), category, member, services: formed, ports: &kept.ports }];
    let (flags, upload) = fronted(fronts(&formed)?.iter().map(|front| (&front.name, front.listen, front.upstream)))?;
    let part = parts(&project, formed, &[], &daemon, &flags, &upload, PartLifetime::Durable)
        .map_err(|errors| io::Error::other(format!("PostgreSQL part could not form: {errors:?}")))?
        .into_iter()
        .next()
        .ok_or_else(|| io::Error::other("`parts` gave no machine of the one part"))?;
    let steps = planned(&project, &[], slice::from_ref(&part), &seen)?;
    let applying = apply_containers::<_, _, DriverError>(
        async |pulled| acquire(&docker, &pulled).await,
        async |change| Box::pin(changed(&docker, change)).await,
        BOUND,
        select_acquisitions(&steps, [&pinned]),
        steps,
    );
    Box::pin(applying).await.map_err(|errors| io::Error::other(format!("PostgreSQL setup failed: {errors:?}")))?;
    Ok(Started { docker, project, backend, instance, held: kept, cleanup })
}
