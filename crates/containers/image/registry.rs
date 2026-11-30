use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::str::FromStr;
use core::{iter, slice};
use std::collections::{BTreeMap, HashMap};
use std::string::FromUtf8Error;

use base64::prelude::BASE64_STANDARD;
use base64::{DecodeError, Engine as _};
use bollard::query_parameters::{PushImageOptions, RemoveImageOptions, TagImageOptions};
use bollard_stubs::models::{ContainerCreateBody, HostConfig, Mount, MountType, PortBinding};
use futures::TryStreamExt as _;
use http::StatusCode;
use http::header::ACCEPT;
use hyper::body::Bytes;
use itertools::{Either, Itertools as _};
use nonempty_collections::{NEVec, nev};
use oci_spec::image::{Digest, ImageManifest, MediaType, ToDockerV2S2 as _};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use serde_json::error::Category;
use serde_path_to_error::Path;
use serde_with::{DeserializeFromStr, MapPreventDuplicates, serde_as};
use validated::Validated;
use zirbana_docker::{Change, Daemon, Docker, Gateway, Project, Steps, Wanted, changed, created, inspect_container, name, network, observe_project, planned, ready};
use zirbana_document::{Container, DOCKER_AUTH_CONFIG, Digests, HUB_KEY, Http, HttpPath, Id, Name, Probe, Ready, Refusal, Registry, Restart, Rule, Start, literal};
use zirbana_plan::Keep;

use crate::acquisition::{Image, ImageSource, referenced, selector, stored};
use crate::solve::hashed;
use crate::{Call, ImageError};

// --- [CONSTANTS] -----------------------------------------------------------------------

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
                Key::Host(written) => Registry::try_new(written.as_str()),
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
        let written = serde_path_to_error::deserialize::<_, Written>(&mut serde_json::Deserializer::from_str(s));
        let Written { auths } = written.map_err(|error| AuthConfigError::Unread { path: error.path().clone(), category: error.inner().classify() })?;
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
    let wanted = registry(gateway)?;
    let name = wanted.name.as_str();
    let held = observe_project(docker, &Project::Registry, bound).await.map_err(crate::raised)?;
    let Steps { prepared, waves, cleared } = planned(&Project::Registry, slice::from_ref(&wanted), &[], &held).map_err(ImageError::from)?;
    for change in iter::chain(prepared, waves.into_iter().flatten()).chain(cleared) {
        match change {
            Change::Unchanged { name: _ } => {
                docker.start_container(name, None).await.map_err(ImageError::from)?;
                ready(docker, &wanted).await.map_err(crate::raised)?;
            }
            change => Box::pin(changed(docker, change)).await.map_err(crate::raised)?,
        }
    }
    let ports = inspect_container(docker, name).await.map_err(ImageError::from)?.and_then(|container| container.network_settings?.ports);
    let published = ports.into_iter().flatten().flat_map(|(_, bindings)| bindings.into_iter().flatten()).find_map(|binding| binding.host_port);
    let published = published.ok_or_else(|| ImageError::Unanswered { subject: name.to_owned() })?;
    let port = published.parse::<u16>().map_err(|source| ImageError::Ported { container: name.to_owned(), source })?;
    Ok(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
}

pub async fn pushed(docker: &Docker, registry: SocketAddr, image: &Digest, backend: &Name, app: &Name) -> Result<Digests<Digest>, NEVec<ImageError>> {
    let (repository, tag) = (format!("{registry}/{backend}/{app}"), image.digest());
    let tagged = format!("{repository}:{tag}");
    docker.tag_image(image.as_ref(), Some(TagImageOptions { repo: Some(repository.clone()), tag: Some(tag.to_owned()) })).await.map_err(ImageError::from)?;
    let options = PushImageOptions { tag: Some(tag.to_owned()), ..PushImageOptions::default() };
    let pushing = docker.push_image(&repository, Some(options), None).try_for_each(async |_| Ok(())).await.map_err(|source| ImageError::registry(tagged.clone(), source));
    let untagged = docker.remove_image(&tagged, Some(RemoveImageOptions { noprune: true, ..RemoveImageOptions::default() }), None).await.map_err(ImageError::from);
    Validated::from(pushing).map2(Validated::from(untagged), |(), _| ()).ok()?;
    let path = format!("/v2/{backend}/{app}/manifests/{tag}");
    let call = || Call::Registry { path: path.clone() };
    let manifest = got(registry, &path).await?;
    let decoded = serde_path_to_error::deserialize::<_, ImageManifest>(&mut serde_json::Deserializer::from_slice(&manifest));
    let decoded = decoded.map_err(|source| ImageError::Undecoded { call: call(), source })?;
    Ok(Digests { manifest: hashed(&manifest), config: decoded.config().digest().clone() })
}

async fn got(address: SocketAddr, path: &str) -> Result<Bytes, ImageError> {
    let manifest = MediaType::ImageManifest;
    #[expect(clippy::expect_used, reason = "An OCI image manifest has a Docker v2 schema 2 media type")]
    let schema2 = manifest.to_docker_v2s2().expect("the Docker type of a manifest");
    let call = Call::Registry { path: path.to_owned() };
    let sent = |source| ImageError::Sent { call: call.clone(), source };
    let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy().build().map_err(sent)?;
    let answer = client.get(format!("http://{address}{path}")).header(ACCEPT, manifest.as_ref()).header(ACCEPT, schema2).send().await.map_err(sent)?;
    let status = answer.status();
    let body = answer.bytes().await.map_err(sent)?;
    (status == StatusCode::OK).ok_or_else(|| ImageError::Answered { call, status, body: String::from_utf8_lossy(&body).into_owned() })?;
    Ok(body)
}

pub fn tunnelled(backend: &Name, app: &Name, port: u16, digests: &Digests<Digest>, daemon: &Daemon) -> Result<Image, ImageError> {
    let held = stored(digests, daemon.store);
    let reference = format!("{}:{port}/{backend}/{app}@{}", Ipv4Addr::LOCALHOST, digests.manifest);
    daemon.loopback.ok_or(ImageError::Untunnelled).map(|()| Image { name: held.to_string(), digest: held.clone(), routes: nev![ImageSource::Registry { reference, signer: None }] })
}

pub fn registry(gateway: Gateway) -> Result<Wanted, ImageError> {
    const PIN: &str = "ghcr.io/distribution/distribution:3.1.2@sha256:d106962e6fe3fa69c178cec77eeeee5edb626b8df6535b7bd6b95e658a0a5ca9";
    const DIGEST: &str = zirbana_document::digest(PIN).unwrap();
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
    Ok(created(&Project::Registry, &row, base, gateway, &selector(&referenced(PIN, DIGEST)), None, &nev![network(&Project::Registry).name])?)
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(crate) mod authentication;

pub(crate) mod manifest;
