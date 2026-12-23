use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeSet;

use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Method, RequestBuilder, Url};
use serde::{Deserialize, Serialize};
use serde_with::{DefaultOnNull, NoneAsEmptyString, serde_as};
use zirbana_accounts::{Provider, ProviderError, http};

use crate::enrollment_keys::{EnrollmentKey, EnrollmentKeySpec};
use crate::peers::Peer;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Netbird;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    endpoint: Url,
    authorization: HeaderValue,
}

impl Client {
    pub fn connect(endpoint: Url, token: &str) -> Result<Self, ProviderError> {
        (!endpoint.cannot_be_a_base()).ok_or_else(|| ProviderError::configuration(PROVIDER, &endpoint, "the management API needs a hierarchical URL"))?;
        let mut authorization = HeaderValue::from_str(&format!("Token {token}")).map_err(ProviderError::sdk(PROVIDER, "encode API authentication"))?;
        authorization.set_sensitive(true);
        Ok(Self { http: http::client()?, endpoint, authorization })
    }

    // --- [PEERS]

    pub async fn peers(&self) -> Result<BTreeSet<Peer>, ProviderError> {
        let listed: Vec<NetbirdPeer> = http::read(PROVIDER, self.request(Method::GET, ["peers"])?).await?;
        Ok(listed.into_iter().map(|peer| Peer { name: peer.name, id: peer.id, addresses: iter::once(peer.ip).chain(peer.ipv6).collect(), connected: Some(peer.connected) }).collect())
    }

    pub async fn delete_peer(&self, id: &str) -> Result<(), ProviderError> { http::delete(PROVIDER, self.request(Method::DELETE, ["peers", id])?).await }

    // --- [SETUP_KEYS]

    pub async fn create_setup_key(&self, spec: &EnrollmentKeySpec<'_>, groups: &BTreeSet<String>) -> Result<EnrollmentKey, ProviderError> {
        #[derive(Serialize)]
        struct Body<'key> {
            name: &'key str,
            #[serde(rename = "type")]
            kind: &'static str,
            expires_in: NonZero<u64>,
            auto_groups: &'key BTreeSet<String>,
            usage_limit: u32,
            ephemeral: bool,
        }

        let body = Body { name: spec.description, kind: "one-off", expires_in: spec.seconds(PROVIDER)?, auto_groups: groups, usage_limit: 1, ephemeral: spec.ephemeral };
        http::write(PROVIDER, self.request(Method::POST, ["setup-keys"])?.json(&body)).await.map(|(_, key)| key)
    }

    pub async fn delete_setup_key(&self, id: &str) -> Result<(), ProviderError> { http::delete(PROVIDER, self.request(Method::DELETE, ["setup-keys", id])?).await }

    fn request<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>) -> Result<RequestBuilder, ProviderError> {
        let mut url = self.endpoint.clone();
        url.path_segments_mut().map_err(|()| ProviderError::sdk(PROVIDER, "address the management API")("expected a hierarchical URL"))?.pop_if_empty().extend(path);
        Ok(self.http.request(method, url).header(AUTHORIZATION, self.authorization.clone()))
    }
}

#[serde_as]
#[derive(Deserialize)]
struct NetbirdPeer {
    id: String,
    name: String,
    ip: IpAddr,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull<NoneAsEmptyString>")]
    ipv6: Option<IpAddr>,
    connected: bool,
}
