use core::iter;
use core::net::IpAddr;
use std::collections::BTreeSet;

use async_trait::async_trait;
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::json;
use serde_with::{DefaultOnNull, NoneAsEmptyString, serde_as};
use zirbana_accounts::{Provider, ProviderError, http};

use crate::peers::{EnrollmentKey, EnrollmentKeySpec, MeshProvider, Peer};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Netbird;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client(http::Client);

impl Client {
    pub fn connect(endpoint: Url, token: &str) -> Result<Self, ProviderError> { http::Client::new(PROVIDER, http::client()?, endpoint)?.authorized("Token", token).map(Self) }
}

#[async_trait(?Send)]
impl MeshProvider for Client {
    async fn list(&self) -> Result<BTreeSet<Peer>, ProviderError> {
        let listed = self.0.get::<Vec<Native>>(["peers"], &[]).await?;
        Ok(listed.into_iter().map(|peer| Peer { name: peer.name, id: peer.id, addresses: iter::once(peer.ip).chain(peer.ipv6).collect(), connected: Some(peer.connected) }).collect())
    }

    async fn delete(&self, peer: &str) -> Result<(), ProviderError> { self.0.delete(["peers", peer]).await }

    async fn create_enrollment_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<EnrollmentKey, ProviderError> {
        let EnrollmentKeySpec { description, groups, ephemeral, .. } = spec;
        let body = json!({ "name": description, "type": "one-off", "expires_in": spec.seconds(PROVIDER)?, "auto_groups": groups, "usage_limit": 1, "ephemeral": ephemeral });
        self.0.write(Method::POST, ["setup-keys"], &body).await
    }

    async fn delete_enrollment_key(&self, key: &str) -> Result<(), ProviderError> { self.0.delete(["setup-keys", key]).await }
}

#[serde_as]
#[derive(Deserialize)]
struct Native {
    id: String,
    name: String,
    ip: IpAddr,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull<NoneAsEmptyString>")]
    ipv6: Option<IpAddr>,
    connected: bool,
}
