use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use oci_spec::image::Platform;
use secrecy::ExposeSecret;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use url::Url;
use zirbana::app::App;
use zirbana::builds::{Buildkit, BuildkitTls};
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::machine::{Machine, MachineReference};
use zirbana::names::{Name, VariableName};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::values::View;
use zirbana_build::{BuildError, Builder, Cache, Capture, Identity, Offer, Tls};
use zirbana_docker::{Docker, ProjectClient};
use zirbana_registry::{platforms, tagged};

use crate::DeploymentError;
use crate::accounts::requirements::identity_variables;
use crate::errors::refused;
use crate::host::docker::LocalEngine;
use crate::host::paths::EngineHome;
use crate::operator::{Context, Operator};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct MachineEngine<'run> {
    docker: Option<&'run Docker>,
    platform: Cow<'run, Platform>,
}

pub(crate) struct Engines<'run>(BTreeMap<&'run Name, MachineEngine<'run>>);

impl<'run> Engines<'run> {
    pub(crate) fn new(machines: &'run [Machine], engine: impl Fn(&Name) -> Option<(&'run Docker, &'run Platform)>, platform: impl Fn(&Name) -> Option<Platform>) -> Self {
        let engines = machines.iter().map(|machine| machine.id.name()).filter_map(|machine| {
            let engine = match engine(machine) {
                Some((docker, platform)) => MachineEngine { docker: Some(docker), platform: Cow::Borrowed(platform) },
                None => MachineEngine { docker: None, platform: Cow::Owned(platform(machine)?) },
            };
            Some((machine, engine))
        });
        Self(engines.collect())
    }

    pub(super) fn docker(&self, machine: &Name) -> Option<&'run Docker> { self.0.get(machine)?.docker }

    pub(super) fn platform(&self, machine: &Name) -> Option<&Platform> { Some(&self.0.get(machine)?.platform) }

    pub(super) fn answering(&self, machine: &Name) -> Option<(&Docker, &Platform)> { self.docker(machine).zip(self.platform(machine)) }
}

struct Candidate<'project> {
    name: String,
    reference: Option<&'project MachineReference>,
    builder: Result<Builder, Vec<Offer>>,
}

impl Candidate<'_> {
    fn offers(&self) -> &[Offer] { self.builder.as_ref().map_or_else(Vec::as_slice, Builder::offers) }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct BuilderChoice {
    pub builders: BTreeMap<String, String>,
    pub pools: BTreeSet<Id<{ Kind::MachinePool }>>,
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
enum Place<'project> {
    #[display("{}", _0.endpoint)]
    Buildkit(&'project Buildkit),
    #[display("local")]
    Local,
    #[display("machine:{_0}")]
    Machine(&'project Name, &'project Docker),
}

#[derive(derive_more::Deref)]
pub(crate) struct Builders<'project> {
    #[deref]
    operator: Operator<'project>,
    opened: Mutex<BTreeMap<String, Builder>>,
    pub members: OnceLock<BTreeMap<Name, ProjectClient>>,
}

impl<'project> Builders<'project> {
    pub(crate) fn new(operator: Operator<'project>) -> Self { Self { operator, opened: Mutex::default(), members: OnceLock::new() } }

    pub(super) fn are_declared(&self) -> bool { !self.builders().is_empty() }

    // --- [SELECTION]

    pub(super) async fn open(&self, engines: &Engines<'_>) -> Result<Vec<Builder>, DeploymentError> {
        Ok(self.candidates(engines).await?.into_iter().filter_map(|candidate| candidate.builder.ok()).collect())
    }

    pub(super) async fn select(&self, capture: &Capture, platforms: &NEVec<Platform>, engines: &Engines<'_>) -> Result<Vec<Builder>, DeploymentError> {
        let candidates = self.candidates(engines).await?;
        let awaited = choose(&candidates, capture, platforms)?.into_iter().find_map(|candidate| candidate.reference.filter(|_| candidate.builder.is_err()));
        awaited.map_or(Ok(()), |reference| Err(self.awaiting(reference)))?;
        Ok(candidates.into_iter().filter_map(|candidate| candidate.builder.ok()).collect())
    }

    pub(super) async fn choice(&self, capture: &Capture, platforms: &NEVec<Platform>, engines: &Engines<'_>) -> Result<BuilderChoice, DeploymentError> {
        if !self.are_declared() {
            return Ok(BuilderChoice::default());
        }
        let candidates = self.candidates(engines).await?;
        let chosen = choose(&candidates, capture, platforms)?;
        let builders = iter::zip(platforms.iter(), &chosen).map(|(platform, candidate)| (platforms::display(platform).to_string(), candidate.name.clone())).collect();
        let pools = chosen.into_iter().filter_map(|candidate| if let MachineReference::Pool(pool) = candidate.reference? { Some(pool.clone()) } else { None });
        Ok(BuilderChoice { builders, pools: pools.collect() })
    }

    pub(crate) fn declared_pools(&self) -> impl Iterator<Item = &'project Id<{ Kind::MachinePool }>> {
        self.builders().iter().filter_map(|declared| if let zirbana::builds::Builder::Machine(MachineReference::Pool(pool)) = declared { Some(pool) } else { None })
    }

    fn awaiting(&self, reference: &MachineReference) -> DeploymentError {
        match reference {
            MachineReference::Machine(machine) => refused(&machine.into(), "builds images, and its Docker is not ready. Apply the whole environment once, which prepares it"),
            MachineReference::Pool(pool) => {
                let site = Site::from(&self.environment.id).keys(&["builds", "builders"]);
                site.refuse(format!("no server of `{pool}` stands, and only an `apply` or a delivery orders one for its builds")).into()
            }
        }
    }

    async fn candidates(&self, engines: &Engines<'_>) -> Result<Vec<Candidate<'project>>, DeploymentError> {
        let opening = stream::iter(self.builders()).then(async |declared| match declared {
            zirbana::builds::Builder::Local => Ok::<_, DeploymentError>(vec![self.candidate(Place::Local, None).await?]),
            zirbana::builds::Builder::Buildkit(server) => Ok(vec![self.candidate(Place::Buildkit(server), None).await?]),
            zirbana::builds::Builder::Machine(reference) => self.machines(reference, engines).await,
        });
        Ok(opening.try_collect::<Vec<_>>().await?.into_iter().flatten().collect())
    }

    async fn candidate(&self, place: Place<'_>, reference: Option<&'project MachineReference>) -> Result<Candidate<'project>, DeploymentError> {
        Ok(Candidate { name: place.to_string(), reference, builder: Ok(self.opened(place).await?) })
    }

    async fn machines(&self, reference: &'project MachineReference, engines: &Engines<'_>) -> Result<Vec<Candidate<'project>>, DeploymentError> {
        let members = self.environment.machines.iter().filter(|machine| reference.includes(machine)).map(|machine| machine.id.name());
        let ordered = |machine: &Name| self.members.get().and_then(|members| members.get(machine)).map(|member| member.docker.clone());
        let (answering, awaited): (Vec<_>, Vec<_>) = members.partition_map(|machine| match ordered(machine).or_else(|| engines.docker(machine).cloned()) {
            Some(docker) => Either::Left((machine, docker)),
            None => Either::Right(engines.platform(machine).cloned()),
        });
        let opening = stream::iter(answering).then(async |(machine, docker)| self.candidate(Place::Machine(machine, &docker), Some(reference)).await);
        let offers = awaited.into_iter().flatten().take(1).map(|native| Offer { native, .. }).collect();
        Ok(Some(opening.try_collect::<Vec<_>>().await?)
            .filter(|open| !open.is_empty())
            .unwrap_or_else(|| vec![Candidate { name: reference.to_string(), reference: Some(reference), builder: Err(offers) }]))
    }

    // --- [CONNECTIONS]

    pub(super) async fn reach_registries(&self) -> Result<(), DeploymentError> {
        if self.document.registries.is_empty() || !self.builders().iter().any(|declared| matches!(declared, zirbana::builds::Builder::Local)) {
            return Ok(());
        }
        let context: &Context<'_> = self;
        LocalEngine::find(EngineHome::User(&self.host.home))?.start(self.run, Some(context)).await.map(drop)
    }

    pub(super) async fn on(&self, machine: &Name, docker: &Docker) -> Result<Builder, DeploymentError> { self.opened(Place::Machine(machine, docker)).await }

    async fn opened(&self, place: Place<'_>) -> Result<Builder, DeploymentError> {
        let (mut opened, name) = (self.opened.lock().await, place.to_string());
        if let Some(builder) = opened.get(&name) {
            return Ok(builder.clone());
        }
        let builder = match place {
            Place::Buildkit(server) => self.connect(server).await.map_err(|error| error.during(format!("open the builder `{name}`")).at(&self.environment.id))?,
            Place::Local => Builder::docker(&self.local_docker().await?.docker).await?,
            Place::Machine(machine, docker) => Builder::docker(docker).await.map_err(|error| DeploymentError::from(error).at(Segment::Machine(machine.clone())))?,
        };
        opened.insert(name, builder.clone());
        Ok(builder)
    }

    async fn connect(&self, Buildkit { endpoint, tls }: &Buildkit) -> Result<Builder, DeploymentError> {
        let url: &Url = endpoint.as_ref();
        if endpoint.is_socket() {
            return Ok(Builder::unix(Path::new(url.path())).await?);
        }
        let address = [url.host_str().unwrap_or_default().to_owned(), url.port().map_or_default(|port| port.to_string())].join(":");
        let tls = tls.as_ref().map(async |BuildkitTls { authority, credential }| {
            let identity = OptionFuture::from(credential.as_ref().map(|prefix| self.identity(prefix))).await.transpose()?;
            Ok::<_, DeploymentError>(Tls { authority: authority.as_ref().map(ToString::to_string), identity })
        });
        Ok(Builder::tcp(&address, OptionFuture::from(tls).await.transpose()?.as_ref()).await?)
    }

    async fn identity(&self, prefix: &VariableName) -> Result<Identity, DeploymentError> {
        let supplied = &self.accounts.credentials().await?.names;
        let [certificate, key] = identity_variables(prefix)
            .map(|name| supplied.get(&name).cloned().ok_or_else(|| refused(&Address::from(&self.environment.id), format!("needs `{name}` for its BuildKit server, which is not set"))));
        Ok(Identity { certificate: certificate?.expose_secret().to_owned(), key: key? })
    }

    // --- [CACHE]

    pub(super) fn cache(&self, app: &App) -> Cache {
        let named = |built: &App, environment: &Environment| {
            let repository = View { document: self.document, environment: Some(environment) }.build_cache()?;
            Some(tagged(repository.as_ref(), &cache_tag(&self.document.backend, built.id.name(), environment.id.name())))
        };
        let others = self.document.environments.iter().filter(|environment| !environment.preview && environment.id != self.environment.id);
        let read = self.document.built_apps(app).into_iter().cartesian_product(iter::once(self.environment).chain(others));
        Cache { export: named(app, self.environment), imports: read.filter_map(|(built, environment)| named(built, environment)).unique().collect() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn choose<'offered, 'project>(candidates: &'offered [Candidate<'project>], capture: &Capture, platforms: &NEVec<Platform>) -> Result<Vec<&'offered Candidate<'project>>, BuildError> {
    let unread = candidates.iter().find(|candidate| candidate.builder.as_ref().is_err_and(Vec::is_empty));
    let chosen = platforms.iter().map(|platform| {
        let selected = capture.select(platform, candidates.iter().map(|candidate| (candidate, candidate.offers())));
        selected.or(unread).ok_or_else(|| BuildError::Unoffered { platform: Box::new(platform.clone()) })
    });
    chosen.collect()
}

pub(crate) fn cache_tag(backend: &Name, app: &Name, environment: &Name) -> String {
    const LONGEST: usize = 100;
    let names = format!("{app}.{environment}");
    let tag = format!("{backend}.{names}");
    if tag.len() <= LONGEST { tag } else { format!("{backend}.{}", hex::encode(&Sha256::digest(names).0[..16])) }
}
