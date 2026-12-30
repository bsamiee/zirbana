use core::iter;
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
use zirbana::machine::MachineReference;
use zirbana::names::{Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_build::{BuildError, Builder, Cache, Capture, Identity, Offer, Tls};
use zirbana_docker::{Docker, Project};
use zirbana_registry::{platforms, tagged};

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::errors::refused;
use crate::host::docker::LocalEngine;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) enum MachineEngine {
    Answering(Docker),
    Awaited(Option<Platform>),
}

enum Candidate<'project> {
    Awaited { reference: &'project MachineReference, offers: Vec<Offer> },
    Open { name: String, reference: Option<&'project MachineReference>, builder: Builder },
}

impl<'project> Candidate<'project> {
    fn offers(&self) -> &[Offer] {
        match self {
            Self::Awaited { offers, .. } => offers,
            Self::Open { builder, .. } => builder.offers(),
        }
    }

    fn name(&self) -> String {
        match self {
            Self::Awaited { reference, .. } => reference.to_string(),
            Self::Open { name, .. } => name.clone(),
        }
    }

    const fn pool(&self) -> Option<&'project Id<{ Kind::MachinePool }>> {
        match self {
            Self::Awaited { reference: MachineReference::Pool(pool), .. } | Self::Open { reference: Some(MachineReference::Pool(pool)), .. } => Some(pool),
            Self::Awaited { reference: MachineReference::Machine(_), .. } | Self::Open { reference: Some(MachineReference::Machine(_)) | None, .. } => None,
        }
    }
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

pub(crate) struct Builders<'project> {
    pub document: &'project Document,
    pub environment: &'project Environment,
    pub host: &'project Host,
    pub accounts: Accounts,
    pub opened: Mutex<BTreeMap<String, Builder>>,
    pub members: OnceLock<BTreeMap<Name, Docker>>,
}

impl<'project> Builders<'project> {
    pub(crate) fn are_declared(&self) -> bool { !self.document.builders(self.environment).is_empty() }

    // --- [SELECTION]

    pub(crate) async fn open(&self, engine: impl Fn(&Name) -> MachineEngine) -> Result<Vec<Builder>, DeploymentError> { self.candidates(engine).await.map(open) }

    pub(crate) async fn select(
        &self,
        capture: &Capture,
        platforms: &NEVec<Platform>,
        engine: impl Fn(&Name) -> MachineEngine,
    ) -> Result<Result<Vec<Builder>, &'project MachineReference>, DeploymentError> {
        let candidates = self.candidates(engine).await?;
        let awaited = choose(&candidates, capture, platforms)?.into_iter().find_map(|candidate| if let Candidate::Awaited { reference, .. } = candidate { Some(*reference) } else { None });
        Ok(awaited.map_or_else(|| Ok(open(candidates)), Err))
    }

    pub(crate) async fn choice(&self, capture: &Capture, platforms: &NEVec<Platform>, engine: impl Fn(&Name) -> MachineEngine) -> Result<BuilderChoice, DeploymentError> {
        let candidates = self.candidates(engine).await?;
        let chosen = choose(&candidates, capture, platforms)?;
        let builders = iter::zip(platforms.iter(), &chosen).map(|(platform, candidate)| (platforms::display(platform).to_string(), candidate.name())).collect();
        Ok(BuilderChoice { builders, pools: chosen.into_iter().filter_map(Candidate::pool).cloned().collect() })
    }

    pub(crate) fn declared_pools(&self) -> impl Iterator<Item = &'project Id<{ Kind::MachinePool }>> {
        self.document.builders(self.environment).iter().filter_map(|declared| if let zirbana::builds::Builder::Machine(MachineReference::Pool(pool)) = declared { Some(pool) } else { None })
    }

    pub(crate) fn awaiting(&self, reference: &MachineReference) -> DeploymentError {
        match reference {
            MachineReference::Machine(machine) => refused(&machine.into(), "builds images, and its Docker is not ready. Apply the whole environment once, which prepares it"),
            MachineReference::Pool(pool) => {
                let site = Site::from(&self.environment.id).keys(&["builds", "builders"]);
                site.refuse(format!("no server of `{pool}` stands, and only an `apply` or a delivery orders one for its builds")).into()
            }
        }
    }

    async fn candidates(&self, engine: impl Fn(&Name) -> MachineEngine) -> Result<Vec<Candidate<'project>>, DeploymentError> {
        let declared = self.document.builders(self.environment);
        let opening = stream::iter(declared).then(async |declared| match declared {
            zirbana::builds::Builder::Local => Ok::<_, DeploymentError>(vec![self.candidate(Place::Local, None).await?]),
            zirbana::builds::Builder::Buildkit(server) => Ok(vec![self.candidate(Place::Buildkit(server), None).await?]),
            zirbana::builds::Builder::Machine(reference) => self.machines(reference, &engine).await,
        });
        Ok(opening.try_collect::<Vec<_>>().await?.into_iter().flatten().collect())
    }

    async fn candidate(&self, place: Place<'_>, reference: Option<&'project MachineReference>) -> Result<Candidate<'project>, DeploymentError> {
        Ok(Candidate::Open { name: place.to_string(), reference, builder: self.opened(place).await? })
    }

    async fn machines(&self, reference: &'project MachineReference, engine: impl Fn(&Name) -> MachineEngine) -> Result<Vec<Candidate<'project>>, DeploymentError> {
        let members = self.environment.machines.iter().filter(|machine| reference.includes(machine)).map(|machine| machine.id.name());
        let taken = |machine: &Name| self.members.get().and_then(|members| members.get(machine)).cloned().map(MachineEngine::Answering);
        let (answering, awaited): (Vec<_>, Vec<_>) = members.partition_map(|machine| match taken(machine).unwrap_or_else(|| engine(machine)) {
            MachineEngine::Answering(docker) => Either::Left((machine, docker)),
            MachineEngine::Awaited(platform) => Either::Right(platform),
        });
        let opening = stream::iter(answering).then(async |(machine, docker)| self.candidate(Place::Machine(machine, &docker), Some(reference)).await);
        let offers = awaited.into_iter().flatten().take(1).map(|native| Offer { native, .. }).collect();
        Ok(Some(opening.try_collect::<Vec<_>>().await?).filter(|open| !open.is_empty()).unwrap_or_else(|| vec![Candidate::Awaited { reference, offers }]))
    }

    // --- [CONNECTIONS]

    pub(crate) async fn reach_registries(&self, run: &Run, project: &Project) -> Result<(), DeploymentError> {
        let is_local = self.document.builders(self.environment).iter().any(|declared| matches!(declared, zirbana::builds::Builder::Local));
        let reaching = (is_local && !self.document.registries.is_empty()).then(async || {
            let engine = LocalEngine::find(EngineHome::User(&self.host.home))?;
            engine.start(run, Some((project, self.document))).await.map(drop)
        });
        OptionFuture::from(reaching).await.unwrap_or(Ok(()))
    }

    pub(crate) async fn on(&self, machine: &Name, docker: &Docker) -> Result<Builder, DeploymentError> { self.opened(Place::Machine(machine, docker)).await }

    async fn opened(&self, place: Place<'_>) -> Result<Builder, DeploymentError> {
        let (mut opened, name) = (self.opened.lock().await, place.to_string());
        if let Some(builder) = opened.get(&name) {
            return Ok(builder.clone());
        }
        let builder = match place {
            Place::Buildkit(server) => self.connect(server).await.map_err(|error| error.during(format!("open the builder `{name}`")).at(&self.environment.id))?,
            Place::Local => Builder::docker(&LocalEngine::find(EngineHome::User(&self.host.home))?.connect().await?).await?,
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
        let tls = tls.as_ref().map(|BuildkitTls { authority, credential }| {
            let identity = credential.as_ref().map(|prefix| self.identity(prefix)).transpose()?;
            Ok::<_, DeploymentError>(Tls { authority: authority.as_ref().map(ToString::to_string), identity })
        });
        Ok(Builder::tcp(&address, tls.transpose()?.as_ref()).await?)
    }

    fn identity(&self, prefix: &VariableName) -> Result<Identity, DeploymentError> {
        let [certificate, key] = identity_variables(prefix).map(|name| {
            let held = self.accounts.credentials.names.get(&name).cloned();
            held.ok_or_else(|| refused(&Address::from(&self.environment.id), format!("needs `{name}` for its BuildKit server, which is not set")))
        });
        Ok(Identity { certificate: certificate?.expose_secret().to_owned(), key: key? })
    }

    // --- [CACHE]

    pub(crate) fn cache(&self, app: &App) -> Cache {
        let named = |built: &App, environment: &Environment| {
            let repository = self.document.build_cache(environment)?;
            Some(tagged(repository.as_ref(), &cache_tag(&self.document.backend, built.id.name(), environment.id.name())))
        };
        let others = self.document.environments.iter().filter(|environment| !environment.preview && environment.id != self.environment.id);
        let read = self.document.built_apps(app).into_iter().cartesian_product(iter::once(self.environment).chain(others));
        Cache { export: named(app, self.environment), imports: read.filter_map(|(built, environment)| named(built, environment)).unique().collect() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn open(candidates: Vec<Candidate<'_>>) -> Vec<Builder> { candidates.into_iter().filter_map(|candidate| if let Candidate::Open { builder, .. } = candidate { Some(builder) } else { None }).collect() }

fn choose<'offered, 'project>(candidates: &'offered [Candidate<'project>], capture: &Capture, platforms: &NEVec<Platform>) -> Result<Vec<&'offered Candidate<'project>>, BuildError> {
    let unread = candidates.iter().find(|candidate| matches!(candidate, Candidate::Awaited { offers, .. } if offers.is_empty()));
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

pub(crate) fn identity_variables(prefix: &VariableName) -> [String; 2] { ["CERTIFICATE", "KEY"].map(|part| format!("{prefix}_{part}")) }
