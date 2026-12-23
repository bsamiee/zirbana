use core::iter;
use core::net::IpAddr;
use std::collections::BTreeSet;

use async_trait::async_trait;
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::json;
use serde_with::{DefaultOnNull, NoneAsEmptyString, serde_as};
use zirbana_accounts::{Provider, ProviderError, http};

use crate::peers::{EnrollmentId, EnrollmentKey, EnrollmentKeySpec, IssuedKey, MeshProvider, Peer, Scope};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Netbird;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client {
    api: http::Client,
    scope: Scope,
}

impl Client {
    pub fn connect(endpoint: Url, token: &str) -> Result<Self, ProviderError> {
        let scope = Scope { provider: PROVIDER, network: endpoint.as_str().trim_end_matches('/').to_owned() };
        let api = http::Client::new(PROVIDER, http::client()?, endpoint)?.authorized("Token", token)?;
        Ok(Self { api, scope })
    }
}

#[async_trait(?Send)]
impl MeshProvider for Client {
    async fn list(&self) -> Result<BTreeSet<Peer>, ProviderError> {
        let listed = self.api.get::<Vec<Native>>(["peers"], &[]).await?;
        Ok(listed
            .into_iter()
            .map(|peer| Peer { name: peer.name, id: peer.id, addresses: iter::once(peer.ip).chain(peer.ipv6).collect(), connected: Some(peer.connected), scope: self.scope.clone() })
            .collect())
    }

    async fn delete(&self, peer: &Peer) -> Result<(), ProviderError> { self.api.delete(["peers", self.scope.resource(&peer.scope, &peer.id)?]).await }

    async fn create_enrollment_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<EnrollmentKey, ProviderError> {
        let EnrollmentKeySpec { description, groups, ephemeral, .. } = spec;
        let body = json!({ "name": description, "type": "one-off", "expires_in": spec.seconds(PROVIDER)?, "auto_groups": groups, "usage_limit": 1, "ephemeral": ephemeral });
        self.api.write::<IssuedKey>(Method::POST, ["setup-keys"], &body).await.map(|key| key.issued(&self.scope))
    }

    async fn delete_enrollment_key(&self, key: &EnrollmentId) -> Result<(), ProviderError> { self.api.delete(["setup-keys", self.scope.resource(&key.scope, &key.id)?]).await }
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
