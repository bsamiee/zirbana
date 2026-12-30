use core::{fmt, iter, num::NonZero};
use std::collections::BTreeMap;

use reqwest::{Method, StatusCode, Url};
use secrecy::SecretString;
use serde::Deserialize;

use crate::errors::ProviderError;
use crate::http;
use crate::{provider::Provider, resource::SecretVersion};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::OpenBao;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client(http::Client);

#[derive(Deserialize)]
struct Entry {
    data: Option<Revision>,
    #[serde(default)]
    errors: Vec<String>,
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

impl Revision {
    fn version(&self) -> Option<NonZero<u64>> { self.metadata.as_ref().map(|metadata| metadata.version) }

    fn secret(self, pinned: Option<NonZero<u64>>) -> Result<SecretVersion<BTreeMap<String, SecretString>>, &'static str> {
        let version = self.version();
        match self {
            _ if pinned.is_some() && pinned != version => Err("a response that does not identify the requested version"),
            Self { metadata: Some(Metadata { destroyed: true, .. }), .. } => Err("a destroyed version"),
            Self { data: Some(value), .. } => Ok(SecretVersion { value, version: version.map(|number| number.to_string()) }),
            Self { metadata: Some(Metadata { deletion_time: Some(time), .. }), data: None } if !time.is_empty() => Err("a deleted version"),
            Self { data: None, .. } => Err("no secret value"),
        }
    }
}

impl Client {
    pub fn connect(endpoint: Url, token: &str) -> Result<Self, ProviderError> {
        let transport = match endpoint.scheme() {
            "http" => http::builder().build().map_err(ProviderError::Client)?,
            _ => http::client()?,
        };
        http::Client::new(PROVIDER, transport, endpoint)?.authorized("Bearer", token).map(Self)
    }

    pub async fn secret(&self, mount: &str, path: &str, version: Option<NonZero<u64>>, namespace: Option<&str>) -> Result<Option<SecretVersion<BTreeMap<String, SecretString>>>, ProviderError> {
        let mount = mount.strip_suffix('/').unwrap_or(mount);
        let route = iter::once("v1").chain(mount.split('/')).chain(["data"]).chain(path.split('/'));
        let request = namespace.into_iter().fold(self.0.request(Method::GET, route)?, |request, namespace| request.header("X-Vault-Namespace", namespace));
        let response = self.0.send(request.query(&[("version", version)])).await?;
        let is_missing = response.status == StatusCode::NOT_FOUND;
        let response = if is_missing { response } else { response.accepted()? };
        let resource = |number: Option<NonZero<u64>>| {
            fmt::from_fn(move |line| {
                write!(line, "{mount}/{path}")?;
                number.iter().try_for_each(|number| write!(line, " version {number}"))
            })
        };
        let unusable = |defect, number| ProviderError::Unusable { provider: PROVIDER, defect, resource: resource(number).to_string() };
        match response.secret_payload::<Entry>(resource(None))? {
            Entry { data: Some(revision), .. } => {
                let number = version.or(revision.version());
                revision.secret(version).map(Some).map_err(|defect| unusable(defect, number))
            }
            Entry { data: None, errors } if is_missing && errors.is_empty() => Ok(None),
            Entry { data: None, .. } if is_missing => Err(response.refused()),
            Entry { data: None, .. } => Err(unusable("no secret value", version)),
        }
    }
}
