use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::str::FromStr;
use core::{iter, slice};
use std::collections::{BTreeMap, HashMap};
use std::string::FromUtf8Error;

use base64::prelude::BASE64_STANDARD;
use base64::{DecodeError, Engine};
use bollard::query_parameters::{PushImageOptions, RemoveImageOptions, TagImageOptions};
use bollard_stubs::models::{ContainerCreateBody, HostConfig, Mount, MountType, PortBinding};
use futures::{TryStreamExt, future, stream};
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator, nev};
use oci_client::Client;
use oci_client::client::{ClientConfig, ClientProtocol};
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::error::Category;
use serde_path_to_error::Path;
use serde_with::{DeserializeFromStr, MapPreventDuplicates, serde_as};
use validated::Validated;
use zirbana_docker::container::{Wanted, created};
use zirbana_docker::endpoint::{Docker, Gateway};
use zirbana_docker::error::DockerError;
use zirbana_docker::project::{Project, name, network};
use zirbana_docker::readiness::{DIGEST, PIN, ready};
use zirbana_docker::rollout::{Change, Steps, changed, inspect_container, observe_project, planned};
use zirbana_document::literal;
use zirbana_document::error::{Refusal, Rule};
use zirbana_document::identity::Id;
use zirbana_document::local::Container;
use zirbana_document::names::Name;
use zirbana_document::process::{Http, HttpPath, Keep, Probe, Ready, Restart, Start};
use zirbana_document::registry::{DOCKER_AUTH_CONFIG, HUB_KEY, Registry};

use crate::acquisition::{Image, acquire, platform_json};
use crate::error::ImageError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Credential {
    user: String,
    token: SecretString,
}

impl Credential {
    #[must_use]
    pub fn user(&self) -> &str { &self.user }

    #[must_use]
    pub const fn token(&self) -> &SecretString { &self.token }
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
        #[derive(DeserializeFromStr, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
        enum Key {
            #[display("{HUB_KEY}")]
            Hub,
            #[display("{HUB}")]
            Bare,
            #[display("{_0}")]
            Host(String),
        }
        impl FromStr for Key {
            type Err = !;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Ok(match s {
                    HUB_KEY => Self::Hub,
                    HUB => Self::Bare,
                    host => Self::Host(host.to_owned()),
                })
            }
        }
        #[serde_as]
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Written {
            #[serde(default)]
            #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
            auths: BTreeMap<Key, Entry>,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Entry {
            auth: SecretString,
        }
        let keyed = |key: &Key| {
            let host = match key {
                Key::Hub => Registry::try_new(HUB),
                Key::Bare => Err(Refusal::Value { rule: Rule::Registry, found: HUB.to_owned() }),
                Key::Host(written) => Registry::try_new(written),
            };
            host.map_err(Unpaired::Host)
        };
        let paired = |Entry { auth }: Entry| match BASE64_STANDARD.decode(auth.expose_secret()).map(String::from_utf8) {
            Ok(Ok(text)) => {
                let text = SecretString::from(text);
                let pair = text.expose_secret().split_once(':').filter(|(user, token)| !user.is_empty() && !token.is_empty());
                pair.map(|(user, token)| Credential { user: user.to_owned(), token: SecretString::from(token) }).ok_or(Unpaired::Pair)
            }
            Ok(Err(FromUtf8Error { .. })) => Err(Unpaired::Utf8),
            Err(DecodeError::InvalidByte(_, _) | DecodeError::InvalidLength(_) | DecodeError::InvalidLastSymbol(_, _) | DecodeError::InvalidPadding) => Err(Unpaired::Base64),
        };
        let Written { auths } = zirbana_document::wire::read(s.as_bytes()).map_err(|error| AuthConfigError::Unread { path: error.path().clone(), category: error.inner().classify() })?;
        let (held, refused) = auths.into_iter().partition_map::<BTreeMap<_, _>, Vec<_>, _, _, _>(|(key, entry)| match keyed(&key).and_then(|host| Ok((host, paired(entry)?))) {
            Ok(pair) => Either::Left(pair),
            Err(reason) => Either::Right((key.to_string(), reason)),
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

pub async fn serve_registry(docker: &Docker, gateway: Gateway, bound: NonZero<usize>) -> Result<SocketAddr, NEVec<ImageError>> {
    let raised = |failures: NEVec<DockerError>| failures.into_nonempty_iter().map(ImageError::from).collect::<NEVec<_>>();
    let wanted = want_registry(gateway)?;
    let name = wanted.name.as_str();
    let held = observe_project(docker, &Project::Registry, bound).await.map_err(raised)?;
    let Steps { prepared, waves, cleared, .. } = planned(&Project::Registry, slice::from_ref(&wanted), &[], &held).map_err(ImageError::from)?;
    let distribution = Image::from_reference(&wanted.image.name, wanted.image.digest.as_ref());
    let probe = Image::from_reference(PIN, DIGEST);
    let (distribution, probe) = future::join(acquire(docker, &distribution), acquire(docker, &probe)).await;
    match (distribution, probe) {
        (Ok(()), Ok(())) => {}
        (Err(mut distribution), Err(probe)) => {
            distribution.extend(probe);
            return Err(distribution);
        }
        (Err(failed), Ok(())) | (Ok(()), Err(failed)) => return Err(failed),
    }
    let changes = iter::chain(prepared, waves.into_iter().flatten()).chain(cleared);
    stream::iter(changes.map(Ok))
        .try_for_each(async |change| match change {
            Change::Unchanged { .. } => ready(docker, &wanted).await.map_err(raised),
            change => Box::pin(changed(docker, change)).await.map_err(raised),
        })
        .await?;
    let mut ports = inspect_container(docker, name).await.map_err(ImageError::from)?.and_then(|container| container.network_settings?.ports).unwrap_or_default();
    let loopback = Ipv4Addr::LOCALHOST.to_string();
    let published = wanted
        .body
        .exposed_ports
        .iter()
        .flatten()
        .filter_map(|port| ports.remove(port).flatten())
        .flatten()
        .find_map(|binding| (binding.host_ip.as_ref() == Some(&loopback)).then_some(binding.host_port).flatten());
    let published = published.ok_or_else(|| ImageError::Unanswered { subject: name.to_owned() })?;
    let port = published.parse::<u16>().map_err(|source| ImageError::Ported { container: name.to_owned(), source })?;
    Ok(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digests {
    pub manifest: Digest,
    pub config: Digest,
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
    let client = Client::try_from(ClientConfig { protocol: ClientProtocol::Http, platform_resolver: None, no_proxy: Some(registry.ip().to_string()), ..ClientConfig::default() })
        .map_err(|source| ImageError::manifest(&reference, source))?;
    docker.tag_image(image.as_ref(), Some(TagImageOptions { repo: Some(repository.clone()), tag: Some(tag.to_owned()) })).await.map_err(ImageError::from)?;
    let options = PushImageOptions { tag: Some(tag.to_owned()), platform: Some(platform_json(platform)) };
    let pushing = docker.push_image(&repository, Some(options), None).try_for_each(async |_| Ok(())).await.map_err(|source| ImageError::from_registry(tagged.clone(), source));
    let untagged = docker.remove_image(&tagged, Some(RemoveImageOptions { noprune: true, ..RemoveImageOptions::default() }), None).await.map_err(ImageError::from);
    Validated::from(pushing).map2(Validated::from(untagged), |(), _| ()).ok()?;
    let (root, variants) = manifest::inspect(&client, &reference, &RegistryAuth::Anonymous).await?;
    let mut matching = variants.into_iter().filter(|variant| {
        variant.platform.os() == platform.os()
            && variant.platform.architecture() == platform.architecture()
            && platform.variant().as_ref().is_none_or(|wanted| variant.platform.variant().as_ref() == Some(wanted))
            && platform.os_version().as_ref().is_none_or(|wanted| variant.platform.os_version().as_ref() == Some(wanted))
    });
    match (matching.next(), matching.next()) {
        (Some(selected), None) => Ok(Publication { root, platform: Digests { manifest: selected.manifest, config: selected.config } }),
        _ => Err(ImageError::Unanswered { subject: format!("{reference} for {}", crate::acquisition::spell_platform(platform)) }.into()),
    }
}

pub fn want_registry(gateway: Gateway) -> Result<Wanted, ImageError> {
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
    let row = Container { id: Id::try_from(distribution).map_err(|refusal| ImageError::Refused(nev![refusal]))?, image: (), keep, port: Some(PORT), on: (), .. };
    Ok(created(&Project::Registry, &row, base, gateway, &Image::from_reference(PIN, DIGEST).selector(), None, &nev![network(&Project::Registry).name])?)
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod manifest;
