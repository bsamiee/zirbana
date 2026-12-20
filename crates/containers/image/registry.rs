use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::str::FromStr;
use core::time::Duration;
use core::{fmt, slice};
use std::collections::{BTreeMap, HashMap};
use std::io;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use bollard::auth::DockerCredentials;
use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, PortBinding};
use bollard::query_parameters::{PushImageOptions, RemoveImageOptions, TagImageOptions};
use futures::TryStreamExt;
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator, nev};
use oci_client::client::{ClientConfig, ClientProtocol};
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::error::Category;
use serde_path_to_error::Path;
use serde_with::{MapPreventDuplicates, serde_as};
use tokio_util::sync::CancellationToken;
use validated::Validated;
use zirbana_docker::DockerError;
use zirbana_docker::container::{Wanted, created};
use zirbana_docker::endpoint::{Docker, Gateway, Store};
use zirbana_docker::project::{Project, name, network};
use zirbana_docker::readiness::{self, ready};
use zirbana_docker::rollout::{Change, changed, gone, inspect_container, observe_project, planned};
use zirbana_document::error::{Refusal, Rule};
use zirbana_document::identity::Id;
use zirbana_document::literal;
use zirbana_document::local::Container;
use zirbana_document::names::Name;
use zirbana_document::process::{Http, HttpPath, Keep, Probe, Ready, Restart, Start};
use zirbana_document::registry::{DOCKER_AUTH_CONFIG, HUB_KEY, Registry};

use crate::acquisition::{Image, acquire, matches_platform, observe_image, platform_json, select_acquisitions};
use crate::error::ImageError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Credential {
    user: Option<String>,
    token: SecretString,
}

impl Credential {
    #[must_use]
    pub const fn new(user: String, token: SecretString) -> Self { Self { user: Some(user), token } }

    #[must_use]
    pub const fn bearer(token: SecretString) -> Self { Self { user: None, token } }

    #[must_use]
    pub fn user(&self) -> Option<&str> { self.user.as_deref() }

    #[must_use]
    pub const fn token(&self) -> &SecretString { &self.token }

    #[must_use]
    pub fn oci(&self) -> RegistryAuth {
        let token = self.token.expose_secret().to_owned();
        match &self.user {
            Some(user) => RegistryAuth::Basic(user.clone(), token),
            None => RegistryAuth::Bearer(token),
        }
    }

    #[must_use]
    pub fn docker(&self) -> DockerCredentials {
        let token = self.token.expose_secret().to_owned();
        match &self.user {
            Some(user) => DockerCredentials { username: Some(user.clone()), password: Some(token), ..DockerCredentials::default() },
            None => DockerCredentials { registrytoken: Some(token), ..DockerCredentials::default() },
        }
    }
}

impl PartialEq for Credential {
    fn eq(&self, other: &Self) -> bool { self.user == other.user && self.token.expose_secret() == other.token.expose_secret() }
}

impl Eq for Credential {}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthConfig {
    pub auths: BTreeMap<Registry, Credential>,
}

impl FromStr for AuthConfig {
    type Err = AuthConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        const HUB: &str = "docker.io";
        #[serde_as]
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Written {
            #[serde(default)]
            #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
            auths: BTreeMap<String, Entry>,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Entry {
            auth: SecretString,
        }
        let keyed = |key: &str| {
            match key {
                HUB_KEY => Registry::try_new(HUB),
                HUB => Err(Refusal::Value { rule: Rule::Registry, found: HUB.to_owned() }),
                host => Registry::try_new(host),
            }
            .map_err(Unpaired::Host)
        };
        let paired = |Entry { auth }: Entry| {
            let decoded = BASE64_STANDARD.decode(auth.expose_secret()).map_err(|_| Unpaired::Base64)?;
            let text = SecretString::from(String::from_utf8(decoded).map_err(|_| Unpaired::Utf8)?);
            text.expose_secret()
                .split_once(':')
                .filter(|(user, token)| !user.is_empty() && !token.is_empty())
                .map(|(user, token)| Credential::new(user.to_owned(), SecretString::from(token)))
                .ok_or(Unpaired::Pair)
        };
        let Written { auths } = zirbana_document::wire::read(s.as_bytes()).map_err(|error| AuthConfigError::Unread { path: error.path().clone(), category: error.inner().classify() })?;
        let (held, refused) = auths.into_iter().partition_map::<BTreeMap<_, _>, Vec<_>, _, _, _>(|(key, entry)| match keyed(&key).and_then(|host| Ok((host, paired(entry)?))) {
            Ok(pair) => Either::Left(pair),
            Err(reason) => Either::Right((key, reason)),
        });
        NEVec::try_from_vec(refused).map_or(Ok(Self { auths: held }), |refused| Err(AuthConfigError::Refused(refused)))
    }
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unpaired {
    #[error(transparent)]
    Host(Refusal),
    #[error("an `auth` that is no standard base64")]
    Base64,
    #[error("an `auth` that is no UTF-8")]
    Utf8,
    #[error("an `auth` that is no `<user>:<token>` with both parts")]
    Pair,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum AuthConfigError {
    #[error(
        "`{}` holds no Docker auth config: {} at `{path}`",
        DOCKER_AUTH_CONFIG,
        match category {
            Category::Io => "an unread byte",
            Category::Syntax => "text that is no JSON",
            Category::Data => "a value of another shape",
            Category::Eof => "text that ends early",
        }
    )]
    Unread { path: Path, category: Category },
    #[error("`{}` holds no Docker auth config: {}", DOCKER_AUTH_CONFIG, _0.iter().format_with("; ", |(key, reason), write| write(&format_args!("{reason} at `auths.{key}`"))))]
    Refused(NEVec<(String, Unpaired)>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn serve(docker: &Docker, gateway: Gateway, bound: NonZero<usize>) -> Result<SocketAddr, NEVec<ImageError>> {
    let raised = |failures: NEVec<DockerError>| failures.into_nonempty_iter().map(ImageError::from).collect::<NEVec<_>>();
    let wanted = wanted(gateway)?;
    let name = wanted.name.as_str();
    let held = observe_project(docker, &Project::Registry, bound).await.map_err(raised)?;
    let steps = planned(&Project::Registry, slice::from_ref(&wanted), &[], &held).map_err(ImageError::from)?;
    let distribution = Image::from_reference(&wanted.image.name, wanted.image.digest.as_ref());
    let acquisitions = select_acquisitions(&steps, [&distribution]);
    let needs_ready = steps.waves.iter().flatten().any(|change| matches!(change, Change::Unchanged { .. } | Change::Update { .. }));
    steps.apply::<_, ImageError, DockerError, ImageError>(async |image| acquire(docker, &image).await, async |change| changed(docker, change).await, bound, acquisitions, Image::selector).await?;
    if needs_ready {
        acquire(docker, &Image::from_reference(readiness::PIN, readiness::DIGEST)).await?;
        ready(docker, &wanted).await.map_err(raised)?;
    }
    let mut ports = inspect_container(docker, name).await.map_err(ImageError::from)?.and_then(|container| container.network_settings?.ports).unwrap_or_default();
    let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let published = wanted.body.exposed_ports.iter().flatten().filter_map(|port| ports.remove(port).flatten()).flatten().find_map(|binding| {
        let address = binding.host_ip?.parse::<IpAddr>().ok()?.to_canonical();
        (address == loopback).then_some(binding.host_port?)
    });
    let published = published.ok_or_else(|| ImageError::Unanswered { subject: name.to_owned() })?;
    let port = published.parse::<NonZero<u16>>().map_err(|source| ImageError::Ported { container: name.to_owned(), source })?;
    Ok(SocketAddr::new(loopback, port.get()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digests {
    pub manifest: Digest,
    pub config: Digest,
}

impl Digests {
    #[must_use]
    pub const fn native_id(&self, store: Store) -> &Digest {
        match store {
            Store::Containerd => &self.manifest,
            Store::Graph => &self.config,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publication {
    pub root: Digest,
    pub platform: Digests,
}

pub async fn push(docker: &Docker, registry: SocketAddr, image: &Digest, platform: &Platform, backend: &Name, app: &Name) -> Result<Publication, NEVec<ImageError>> {
    let (repository, tag) = (format!("{registry}/{backend}/{app}"), image.digest());
    let tagged = format!("{repository}:{tag}");
    let reference = tagged.parse::<Reference>().map_err(|source| ImageError::Reference { image: tagged.clone(), source })?;
    let options = || ClientConfig {
        protocol: ClientProtocol::Http,
        no_proxy: Some(registry.ip().to_string()),
        connect_timeout: Some(Duration::from_secs(30)),
        read_timeout: Some(Duration::from_mins(2)),
        ..ClientConfig::default()
    };
    let client = Client::with_config(options, Ok(AuthConfig::default()), BTreeMap::new())?;
    client.push(docker, image, &reference, platform).await
}

impl Client {
    pub async fn push(&self, docker: &Docker, image: &Digest, target: &Reference, platform: &Platform) -> Result<Publication, NEVec<ImageError>> {
        let (Some(tag), None) = (target.tag(), target.digest()) else {
            return Err(ImageError::RegistryTag { reference: Box::new(target.clone()) }.into());
        };
        let credential = self.signer(target)?.map(|signer| signer.credential.docker());
        let repo = format!("{}/{}", target.registry(), target.repository());
        let tagged = format!("{repo}:{tag}");
        let prior = observe_image(docker, &tagged, None).await?;
        match prior.as_ref() {
            Some(prior) if !prior.carries(image) => return Err(ImageError::Moved { image: tagged, digest: image.clone() }.into()),
            Some(_) | None => {}
        }
        let created = prior.is_none();
        let target_options = PushImageOptions { tag: Some(tag.to_owned()), platform: Some(platform_json(platform)) };
        let tagging = TagImageOptions { repo: Some(repo.clone()), tag: Some(tag.to_owned()) };
        let (docker, image) = (docker.clone(), image.clone());
        let stopped = CancellationToken::new();
        let _cancel = stopped.clone().drop_guard();
        tokio::spawn(async move {
            if stopped.is_cancelled() {
                return Err(ImageError::Io(io::ErrorKind::Interrupted.into()).into());
            }
            let applied = async {
                if created {
                    docker.tag_image(image.as_ref(), Some(tagging)).await?;
                }
                tokio::select! {
                    biased;
                    () = stopped.cancelled() => Err(ImageError::Io(io::ErrorKind::Interrupted.into())),
                    sent = docker.push_image(&repo, Some(target_options), credential).try_for_each(async |_| Ok(())) =>
                        sent.map_err(|source| ImageError::from_registry(tagged.clone(), source)),
                }
            }
            .await;
            let removed = async {
                if created && observe_image(&docker, &tagged, None).await?.is_some_and(|held| held.carries(&image)) {
                    let options = RemoveImageOptions { noprune: true, ..RemoveImageOptions::default() };
                    gone(docker.remove_image(&tagged, Some(options), None).await)?;
                }
                Ok::<_, ImageError>(())
            }
            .await;
            Validated::from(applied).map2(Validated::from(removed), |(), ()| ()).ok()
        })
        .await
        .map_err(io::Error::other)
        .map_err(ImageError::from)??;

        let held = self.inspect(target, Some(platform), NonZero::<usize>::MIN).await?;
        let mut matching = held.variants.into_iter().filter(|variant| matches_platform(&variant.platform, platform));
        match (matching.next(), matching.next()) {
            (Some(selected), None) => Ok(Publication { root: held.image.digest, platform: Digests { manifest: selected.manifest, config: selected.config } }),
            _ => Err(ImageError::Unanswered { subject: format!("{target} for {}", crate::acquisition::spell_platform(platform)) }.into()),
        }
    }
}

pub fn wanted(gateway: Gateway) -> Result<Wanted, ImageError> {
    const PIN: &str = crate::closure::IMAGES.registry;
    const DIGEST: &str = zirbana_document::catalog::digest(PIN).unwrap();
    const PORT: NonZero<u16> = NonZero::new(5000).unwrap();
    let (http, distribution) = (Http { port: PORT, path: const { HttpPath::from_static("/v2/") } }, literal!(Name, "distribution"));
    let exposed = format!("{PORT}/tcp");
    let binding = PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: None };
    let store = Mount { target: Some("/var/lib/registry".to_owned()), source: Some(name(&Project::Registry, &distribution)), typ: Some(MountType::VOLUME), ..Mount::default() };
    let ports = HashMap::from([(exposed.clone(), Some(vec![binding]))]);
    let host_config = HostConfig { mounts: Some(vec![store]), port_bindings: Some(ports), ..HostConfig::default() };
    let base = ContainerCreateBody { exposed_ports: Some(vec![exposed]), host_config: Some(host_config), ..ContainerCreateBody::default() };
    let keep = Keep { start: Start::Boot, restart: Restart::Always, ready: Some(Ready::Probe { probe: Probe::Http(http), .. }), .. };
    let row = Container { id: Id::try_from(distribution)?, image: (), keep, port: Some(PORT), on: (), .. };
    Ok(created(&Project::Registry, &row, base, gateway, &Image::from_reference(PIN, DIGEST).selector(), None, &nev![network(&Project::Registry).name])?)
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod manifest;

pub struct Client {
    anonymous: oci_client::Client,
    authenticated: oci_client::Client,
    credentials: Result<AuthConfig, AuthConfigError>,
    mirrors: BTreeMap<Registry, Registry>,
}

impl fmt::Debug for Client {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result { output.debug_struct("Client").field("mirrors", &self.mirrors).finish_non_exhaustive() }
}
