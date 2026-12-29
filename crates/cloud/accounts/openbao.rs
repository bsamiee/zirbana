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
        let mount = mount.strip_suffix('/').unwrap_or(mount);
        let route = iter::once("v1").chain(mount.split('/')).chain(["data"]).chain(path.split('/'));
        let request = self.0.request(Method::GET, route)?;
        let request = namespace.into_iter().fold(request, |request, namespace| request.header("X-Vault-Namespace", namespace));
        let request = version.into_iter().fold(request, |request, version| request.query(&[("version", version)]));
        let response = self.0.send(request).await?;
        let response = match response.status {
            StatusCode::NOT_FOUND => response,
            _ => response.accepted()?,
        };
        let entry = response.secret_payload::<Entry>(format_args!("{mount}/{path}"))?;
        let returned = entry.data.as_ref().and_then(|revision| revision.metadata.as_ref()).map(|metadata| metadata.version);
        let defect = match (response.status, entry.data) {
            (StatusCode::NOT_FOUND, None) if entry.errors.is_some_and(|errors| !errors.is_empty()) => return Err(response.refused()),
            (StatusCode::NOT_FOUND, None) => return Ok(None),
            _ if version.is_some() && version != returned => "a response that does not identify the requested version",
            (_, Some(Revision { metadata: Some(Metadata { destroyed: true, .. }), .. })) => "a destroyed version",
            (_, Some(Revision { metadata: Some(Metadata { deletion_time: Some(time), .. }), data: None })) if !time.is_empty() => "a deleted version",
            (status, Some(Revision { data: Some(value), .. })) if status.is_success() => return Ok(Some(crate::SecretVersion { value, version: returned.map(|number| number.to_string()) })),
            _ => "no secret value",
        };
        let resource = match version.or(returned) {
            Some(number) => format!("{mount}/{path} version {number}"),
            None => format!("{mount}/{path}"),
        };
        Err(ProviderError::Unusable { provider: Provider::OpenBao, defect, resource })
    }
}
