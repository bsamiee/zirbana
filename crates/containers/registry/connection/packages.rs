use std::io;

use bytes::Bytes;
use futures::{TryStreamExt, stream};
use http::{Method, header::ACCEPT};
use secrecy::ExposeSecret;
use serde::Deserialize;

use crate::connection::challenge::sensitive;
use crate::connection::{Registry, repeated};
use crate::credentials::{Credential, Host};
use crate::errors::RegistryError;
use crate::manifest::decode;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(crate) struct Version {
    pub(crate) url: String,
    pub(crate) name: String,
    pub(crate) metadata: Metadata,
}

#[derive(Deserialize)]
pub(crate) struct Metadata {
    pub(crate) container: Container,
}

#[derive(Deserialize)]
pub(crate) struct Container {
    pub(crate) tags: Vec<String>,
}

#[derive(Deserialize)]
struct Account {
    r#type: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Registry {
    pub(crate) fn has_packages(&self) -> bool { self.host == Host::GITHUB }

    pub(crate) async fn versions(&self, repository: &str) -> Result<Vec<Version>, RegistryError> {
        const API: &str = "https://api.github.com";
        let (owner, package) = repository.split_once('/').unwrap_or((repository, ""));
        let account = format!("{API}/users/{owner}");
        let owners = match decode::<Account>(&account, &self.call(Method::GET, &account).await?)?.r#type.as_str() {
            "Organization" => "orgs",
            _ => "users",
        };
        let versions = format!("{API}/{owners}/{owner}/packages/container/{}/versions?per_page=100&page=", package.replace('/', "%2F"));
        let pages = stream::try_unfold(1_u32, async |page| {
            let address = format!("{versions}{page}");
            let listed = decode::<Vec<Version>>(&address, &self.call(Method::GET, &address).await?)?;
            Ok::<_, RegistryError>((!listed.is_empty()).then_some((listed, page + 1)))
        });
        pages.try_concat().await
    }

    pub(crate) async fn delete_version(&self, address: &str) -> Result<(), RegistryError> { self.call(Method::DELETE, address).await.map(drop) }

    async fn call(&self, method: Method, address: &str) -> Result<Bytes, RegistryError> {
        let Some(Credential::Password(_, token) | Credential::Identity(token)) = self.login(None).await? else {
            return Err(RegistryError::Unauthorized { host: self.host.clone(), repository: address.to_owned() });
        };
        let authorization = sensitive("Bearer", token.expose_secret()).map_err(io::Error::other)?;
        let request = http::Request::builder().method(method).uri(address).header(ACCEPT, "application/vnd.github+json").header("X-GitHub-Api-Version", "2026-03-10");
        let (parts, body) = request.body(Bytes::new()).map_err(io::Error::other)?.into_parts();
        repeated(async || self.accepted(address, self.exchange(&parts, &body, Some(&authorization)).await).await).await
    }
}
