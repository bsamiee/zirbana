use core::{iter, num::NonZero};
use std::collections::BTreeMap;

use reqwest::{Method, StatusCode, Url};
use secrecy::SecretString;
use serde::Deserialize;

use crate::errors::ProviderError;
use crate::http;
use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client(http::Client);

#[derive(Deserialize)]
struct Entry {
    data: Option<Revision>,
    errors: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Revision {
    data: Option<BTreeMap<String, SecretString>>,
    metadata: Option<Metadata>,
}

#[derive(Deserialize)]
struct Metadata {
    version: NonZero<u64>,
    #[serde(default)]
    destroyed: bool,
    deletion_time: Option<String>,
}

impl Client {
    pub fn connect(endpoint: Url, token: &str) -> Result<Self, ProviderError> {
        let transport = match endpoint.scheme() {
            "http" => http::builder().build().map_err(ProviderError::Client)?,
            _ => http::client()?,
        };
        http::Client::new(Provider::OpenBao, transport, endpoint)?.authorized("Bearer", token).map(Self)
    }

    pub async fn secret(&self, mount: &str, path: &str, version: Option<NonZero<u64>>, namespace: Option<&str>) -> Result<Option<crate::SecretVersion<BTreeMap<String, SecretString>>>, ProviderError> {
        let route = iter::once("v1").chain(mount.split('/')).chain(["data"]).chain(path.split('/'));
        let request = self.0.request(Method::GET, route)?;
        let request = namespace.into_iter().fold(request, |request, namespace| request.header("X-Vault-Namespace", namespace));
        let request = version.into_iter().fold(request, |request, version| request.query(&[("version", version)]));
        let response = self.0.send(request).await?;
        let response = match response.status {
            StatusCode::NOT_FOUND => response,
            _ => response.accepted()?,
        };
        let entry = http::parse::<Entry>(&response.body).map_err(|source| ProviderError::Undecoded { call: response.call.clone(), source })?;
        match (response.status, entry.data) {
            (StatusCode::NOT_FOUND, None) if entry.errors.is_some_and(|errors| !errors.is_empty()) => Err(response.refused()),
            (StatusCode::NOT_FOUND, None) => Ok(None),
            (status, Some(Revision { data: Some(value), metadata })) if status.is_success() => Ok(Some(crate::SecretVersion { value, version: metadata.map(|metadata| metadata.version.to_string()) })),
            (_, Some(Revision { metadata: Some(metadata), .. })) => {
                let defect = match &metadata {
                    Metadata { destroyed: true, .. } => "a destroyed version",
                    Metadata { deletion_time: Some(time), .. } if !time.is_empty() => "a deleted version",
                    _ => "no secret value",
                };
                Err(ProviderError::Unusable { provider: Provider::OpenBao, defect, resource: format!("{mount}/{path} version {}", metadata.version) })
            }
            _ => Err(ProviderError::Unusable { provider: Provider::OpenBao, defect: "no secret value", resource: format!("{mount}/{path}") }),
        }
    }
}
