use core::iter;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::OnceLock;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::image::Platform;
use secrecy::ExposeSecret;
use sha2::{Digest, Sha256};
use url::Url;
use zirbana::View;
use zirbana::app::App;
use zirbana::builds::{Buildkit, BuildkitTls};
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::machine::{Machine, MachineReference};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind, Segment};
use zirbana_build::{BuildError, Builder, Cache, Capture, Certificate, ClientTlsConfig, Identity, Offer};
use zirbana_docker::{Docker, ProjectClient};
use zirbana_registry::{platforms, tagged};

use crate::DeploymentError;
use crate::accounts::credentials::identity_variables;
use crate::errors::refused;
use crate::host::docker::LocalEngine;
use crate::host::paths::EngineHome;
use crate::operator::{Context, Operator};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Engine<'run> {
    pub machine: &'run Name,
    pub docker: &'run Docker,
    pub platform: &'run Platform,
}

pub(crate) struct Engines<'run>(BTreeMap<&'run Name, (Option<&'run Docker>, Cow<'run, Platform>)>);

impl<'run> Engines<'run> {
    pub(crate) fn new(machines: &'run [Machine], engine: impl Fn(&Name) -> Option<(&'run Docker, &'run Platform)>, platform: impl Fn(&Name) -> Option<Platform>) -> Self {
        let engines = machines.iter().map(|machine| machine.id.name()).filter_map(|machine| {
            let (docker, observed) = engine(machine).unzip();
            Some((machine, (docker, observed.map(Cow::Borrowed).or_else(|| platform(machine).map(Cow::Owned))?)))
        });
        Self(engines.collect())
    }

    pub(super) fn docker(&self, machine: &Name) -> Option<&'run Docker> { self.0.get(machine)?.0 }
    pub(super) fn platform(&self, machine: &Name) -> Option<&Platform> { Some(&self.0.get(machine)?.1) }
}

#[derive(Clone)]
pub(crate) struct Candidate<'project> {
    pub name: String,
    pub(super) reference: Option<&'project MachineReference>,
    pub(super) builder: Result<Builder, Option<Offer>>,
}

#[derive(derive_more::Deref)]
pub(crate) struct Builders<'project> {
    #[deref]
    operator: Operator<'project>,
    opened: zirbana_accounts::Cache,
    pub members: OnceLock<BTreeMap<Name, ProjectClient>>,
}

impl<'project> Builders<'project> {
    pub(crate) fn new(operator: Operator<'project>) -> Self { Self { operator, opened: zirbana_accounts::Cache::default(), members: OnceLock::new() } }

    pub(crate) fn declared_pools(&self) -> impl Iterator<Item = &'project Id<{ Kind::MachinePool }>> {
        self.builders().iter().filter_map(|declared| if let zirbana::builds::Builder::Machine(MachineReference::Pool(pool)) = declared { Some(pool) } else { None })
    }

    pub(super) fn are_declared(&self) -> bool { !self.builders().is_empty() }

    pub(super) fn cache(&self, app: &App) -> Cache {
        let named = |built: &App, environment: &Environment| {
            let repository = View::new(self.document, environment).build_cache()?;
            Some(tagged(repository.as_ref(), &cache_tag(&self.document.backend, built.id.name(), environment.id.name())))
        };
        let others = self.document.environments.iter().filter(|environment| !environment.preview && environment.id != self.environment.id);
        let read = self.document.built_apps(app).into_iter().cartesian_product(iter::once(self.environment).chain(others));
        Cache { export: named(app, self.environment), imports: read.filter_map(|(built, environment)| named(built, environment)).unique().collect() }
    }

    pub(super) async fn select(&self, capture: &Capture, platforms: &NEVec<Platform>, engines: &Engines<'_>, own: impl IntoIterator<Item = Engine<'_>>) -> Result<Vec<Builder>, DeploymentError> {
        if !self.document.registries.is_empty() && self.builders().iter().any(|declared| matches!(declared, zirbana::builds::Builder::Local)) {
            let context: &Context<'_> = self;
            LocalEngine::find(EngineHome::User(&self.host.home))?.start(self.run, Some(context)).await?;
        }
        let candidates = self.candidates(engines, own).await?;
        match self.choice(&candidates, capture, platforms)?.into_values().find_map(|candidate| candidate.reference.filter(|_| candidate.builder.is_err())) {
            None => Ok(candidates.into_iter().filter_map(|candidate| candidate.builder.ok()).collect()),
            Some(MachineReference::Machine(machine)) => Err(refused(&machine.into(), "builds images, and its Docker is not ready. Apply the whole environment once, which prepares it")),
            Some(MachineReference::Pool(pool)) => {
                let site = Site::from(&self.environment.id).keys(&["builds", "builders"]);
                Err(site.refuse(format!("no server of `{pool}` stands, and only an `apply` or a delivery orders one for its builds")).into())
            }
        }
    }

    pub(super) fn choice(&self, candidates: &[Candidate<'project>], capture: &Capture, platforms: &NEVec<Platform>) -> Result<BTreeMap<String, Candidate<'project>>, BuildError> {
        let unread = candidates.iter().find(|candidate| candidate.builder.as_ref().is_err_and(Option::is_none));
        let chosen = platforms.iter().filter(|_| self.are_declared()).map(|platform| {
            let offers = candidates.iter().filter_map(|candidate| Some((candidate, candidate.builder.as_ref().map_or_else(Option::as_ref, |builder| Some(&builder.offer))?)));
            let selected = capture.select(platform, offers);
            Ok((platforms::display(platform).to_string(), selected.or_else(|unoffered| unread.ok_or(unoffered))?.clone()))
        });
        chosen.collect()
    }

    pub(super) async fn candidates(&self, engines: &Engines<'_>, own: impl IntoIterator<Item = Engine<'_>>) -> Result<Vec<Candidate<'project>>, DeploymentError> {
        let declared = stream::iter(self.builders()).then(async |declared| match declared {
            zirbana::builds::Builder::Local => Ok(vec![self.opened("local".to_owned(), None, async || Ok(Builder::docker(&self.local_docker().await?.docker).await?)).await?]),
            zirbana::builds::Builder::Buildkit(server) => {
                let opening = async || self.connect(server).await.map_err(|error| error.during(format!("open the builder `{}`", server.endpoint)).at(&self.environment.id));
                Ok(vec![self.opened(server.endpoint.to_string(), None, opening).await?])
            }
            zirbana::builds::Builder::Machine(reference) => {
                let members = self.environment.machines.iter().filter(|machine| reference.includes(machine)).map(|machine| machine.id.name());
                let ordered = |machine: &Name| self.members.get().and_then(|members| members.get(machine)).map(|member| &member.docker);
                let places = members.map(|machine| ordered(machine).or_else(|| engines.docker(machine)).map(|docker| (machine, docker)).ok_or_else(|| engines.platform(machine)));
                let (answering, awaited): (Vec<_>, Vec<_>) = places.partition_result();
                if answering.is_empty() {
                    let offer = awaited.into_iter().flatten().next().map(|native| Offer { native: native.clone(), .. });
                    return Ok(vec![Candidate { name: reference.to_string(), reference: Some(reference), builder: Err(offer) }]);
                }
                stream::iter(answering).then(async |(machine, docker)| self.hosted(Some(reference), machine, docker).await).try_collect().await
            }
        });
        let own = own.into_iter().filter(|_| !self.are_declared());
        let own = stream::iter(own).then(async |Engine { machine, docker, .. }| self.hosted(None, machine, docker).await.map(|candidate| vec![candidate]));
        declared.chain(own).try_concat().await
    }

    async fn hosted(&self, reference: Option<&'project MachineReference>, machine: &Name, docker: &Docker) -> Result<Candidate<'project>, DeploymentError> {
        let opening = async || Builder::docker(docker).await.map_err(|error| DeploymentError::from(error).at(Segment::Machine(machine.clone())));
        self.opened(format!("machine:{machine}"), reference, opening).await
    }

    async fn opened(
        &self,
        name: String,
        reference: Option<&'project MachineReference>,
        opening: impl AsyncFnOnce() -> Result<Builder, DeploymentError>,
    ) -> Result<Candidate<'project>, DeploymentError> {
        let builder = Ok(self.opened.get(&name, opening).await?);
        Ok(Candidate { name, reference, builder })
    }

    async fn connect(&self, Buildkit { endpoint, tls }: &Buildkit) -> Result<Builder, DeploymentError> {
        let tls = tls.as_ref().map(async |BuildkitTls { authority, credential }| {
            let identity = credential.as_ref().map(async |prefix| {
                let supplied = self.accounts.credentials().await?;
                let [certificate, key] = identity_variables(prefix).map(|name| supplied.require(&name));
                Ok::<_, DeploymentError>(Identity::from_pem(certificate?.expose_secret(), key?.expose_secret()))
            });
            let trusted =
                authority.as_ref().map_or_else(|| ClientTlsConfig::new().with_native_roots(), |authority| ClientTlsConfig::new().ca_certificate(Certificate::from_pem(authority.to_string())));
            Ok::<_, DeploymentError>(OptionFuture::from(identity).await.transpose()?.into_iter().fold(trusted, ClientTlsConfig::identity))
        });
        Ok(Builder::buildkit(AsRef::<Url>::as_ref(endpoint).as_str(), OptionFuture::from(tls).await.transpose()?).await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn cache_tag(backend: &Name, app: &Name, environment: &Name) -> String {
    const LONGEST: usize = 100;
    let names = format!("{app}.{environment}");
    let tag = format!("{backend}.{names}");
    if tag.len() <= LONGEST { tag } else { format!("{backend}.{}", hex::encode(&Sha256::digest(names).0[..16])) }
}
