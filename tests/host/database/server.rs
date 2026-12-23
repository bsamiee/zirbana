use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{Connection, PgConnection};
use zirbana::names::Name;
use zirbana::resource::postgres::Extension;
use zirbana::service::ServiceKind;
use zirbana_deployment::RecordError;
use zirbana_deployment::containers::pinned;
use zirbana_deployment::ingress::proxies::listeners;
use zirbana_deployment::ownership::project;
use zirbana_deployment::record::{CredentialKind, CredentialRequest, Instance, Record, assign_ports, draw_credentials, draw_secrets};
use zirbana_deployment::services::assembly::{Formed, PartLifetime, fronts, parts};
use zirbana_deployment::services::definitions::traefik::{FRONTS, USER};
use zirbana_deployment::services::definitions::{self, ServiceMode};
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::ports::published;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{Docker, ImageReference, Label, Project};
use zirbana_placement::catalog::postgres::installation::Installation;
use zirbana_placement::catalog::postgres::{POOLER_PORT, PORT};
use zirbana_placement::catalog::{Generated, Member, requirements};
use zirbana_postgres::Endpoints;
use zirbana_state::errors::StateFailure;
use zirbana_state::file::update;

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
    fn port(&self, port: NonZero<u16>) -> Result<NonZero<u16>, RecordError> {
        self.held.ports.get(&port).copied().ok_or_else(|| RecordError::Missing { instance: self.instance.clone(), field: format!("port {port}") })
    }

    pub(crate) fn pooler(&self) -> Result<NonZero<u16>, RecordError> { self.port(POOLER_PORT) }

    pub(crate) fn address(&self) -> Result<Endpoints<'_>, RecordError> {
        let password = self.held.secrets.get(&Generated::Password).ok_or_else(|| RecordError::Missing { instance: self.instance.clone(), field: Generated::Password.to_string() })?;
        Ok(Endpoints { server: self.port(PORT)?, pooler: Some(self.pooler()?), password, .. })
    }

    pub(crate) fn credential(&self, role: &str) -> Result<&SecretString, RecordError> {
        self.held.share_secret(role, Generated::Password).ok_or_else(|| RecordError::Missing { instance: self.instance.clone(), field: format!("password of `{role}`") })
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
    let (backend, instance, (category, member)) = (Name::try_new(unique(case))?, Name::try_new("postgres")?, (ServiceKind::RelationalDatabase, Member::Postgres));
    let project = project(&backend, &Name::try_new("local").map_err(io::Error::other)?);
    let cleanup = Cleanup::labelled(&docker, Label::Project, project.to_string(), None);
    let seen = docker.observe_project(&project, BOUND).await.map_err(|errors| io::Error::other(format!("Docker observation failed: {errors:?}")))?;
    let (names, publishing) = (seen.volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>(), published(&seen.containers));
    let stated = requirements(category, member).ok_or_else(|| io::Error::other("the catalog gives PostgreSQL no machine requirements"))?;
    let (owned, volume) = (instance.clone(), project.container_name(&instance));
    let (mut record, ()) = update(store.path(), &backend, move |record: Record| -> Result<_, DeploymentError> {
        let drawn = draw_secrets(record, &[CredentialRequest { instance: owned.clone(), volume: Some(volume.as_str()), secrets: stated.secrets }], &names, UnwrapErr(SysRng))?;
        let secrets = drawn.instances.get(&owned).map(|drew| &drew.secrets).ok_or_else(|| io::Error::other("the store drew no record of the instance"))?;
        let units = definitions::services((category, member), &owned, ServiceMode::Deployed, secrets)
            .map_err(|missing| io::Error::other(format!("the store drew no secret the member reads: {missing:?}")))?
            .ok_or_else(|| io::Error::other("no service definition of PostgreSQL"))?;
        let ports = units.iter().map(|unit| (&owned, unit.port)).collect::<Vec<_>>();
        let asked = asks.iter().map(|(name, kind)| (name.as_str(), *kind));
        Ok((draw_credentials(assign_ports(drawn, ports, &publishing, &BTreeSet::new())?.0, &owned, asked, UnwrapErr(SysRng)), ()))
    })
    .await?;
    let kept = record.instances.remove(&instance).ok_or_else(|| io::Error::other("the store kept no record of the instance"))?;
    let installation = Installation::requested(requests).map_err(io::Error::other)?;
    let mut formed = definitions::services((category, member), &instance, ServiceMode::Deployed, &kept.secrets)
        .map_err(|missing| io::Error::other(format!("the store kept no secret the member reads: {missing:?}")))?
        .ok_or_else(|| io::Error::other("no service definition of PostgreSQL"))?;
    let daemon = docker.daemon().await?;
    definitions::postgres::configure(formed.first_mut(), &installation, &BTreeMap::new()).map_err(io::Error::other)?;
    let image = pinned(&installation.image());
    let formed = vec![Formed { instance: instance.clone(), image: ImageReference::from(&image), category, member, services: formed, ports: &kept.ports }];
    let (flags, bytes) = listeners(fronts(&formed)?.iter().map(|front| (&front.name, front.listen, front.upstream)))?;
    let upload = Upload { path: FRONTS.to_owned(), uid: USER.0, gid: USER.1, bytes: bytes.into(), .. };
    let parts = parts(&project, formed, &[], &daemon, &flags, &upload, PartLifetime::Durable).map_err(|errors| io::Error::other(format!("PostgreSQL part could not requirements: {errors:?}")))?;
    let plan = Plan::new(&project, &[], &parts, &seen)?;
    let images = plan.images([&image])?;
    Box::pin(docker.apply_plan(&project, plan, images, &BTreeSet::new(), BOUND)).await.map_err(|errors| io::Error::other(format!("PostgreSQL setup failed: {errors:?}")))?;
    Ok(Started { docker, project, backend, instance, held: kept, cleanup })
}
