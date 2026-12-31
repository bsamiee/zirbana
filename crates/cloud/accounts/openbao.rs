use core::{fmt, iter, num::NonZero};
use std::collections::BTreeMap;

use reqwest::{Method, StatusCode, Url};
use secrecy::SecretString;
use serde::Deserialize;

use crate::errors::{ProviderError, Status};
use crate::http::{self, Protocol, Response};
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

impl Client {
    pub fn connect(endpoint: Url, token: &str) -> Result<Self, ProviderError> {
        let transport = match endpoint.scheme() {
            "http" => http::builder().build().map_err(ProviderError::sdk(PROVIDER, "open an HTTP client"))?,
            _ => http::client()?,
        };
        let open = |answer: Response| if answer.status == StatusCode::NOT_FOUND { Ok(answer) } else { answer.accepted() };
        http::Client::new(PROVIDER, transport, endpoint)?.with_protocol(Protocol { open, .. }).authorized("Bearer", token).map(Self)
    }

    pub async fn secret(&self, mount: &str, path: &str, version: Option<NonZero<u64>>, namespace: Option<&str>) -> Result<Option<SecretVersion<BTreeMap<String, SecretString>>>, ProviderError> {
        let mount = mount.strip_suffix('/').unwrap_or(mount);
        let route = iter::once("v1").chain(mount.split('/')).chain(["data"]).chain(path.split('/'));
        let request = namespace.into_iter().fold(self.0.request(Method::GET, route)?, |request, namespace| request.header("X-Vault-Namespace", namespace));
        let response = self.0.send(request.query(&[("version", version)])).await?;
        let is_missing = response.status == StatusCode::NOT_FOUND;
        let resource = |number: Option<NonZero<u64>>| {
            fmt::from_fn(move |line| {
                write!(line, "{mount}/{path}")?;
                number.iter().try_for_each(|number| write!(line, " version {number}"))
            })
        };
        let unusable = |defect, number| ProviderError::Unusable { provider: PROVIDER, defect, resource: resource(number).to_string() };
        match response.secret_payload::<Entry>(resource(None))? {
            Entry { data: Some(Revision { data, metadata }), .. } => {
                let found = metadata.as_ref().map(|metadata| metadata.version);
                let value = match metadata {
                    _ if version.is_some() && version != found => Err("a response that does not identify the requested version"),
                    Some(Metadata { destroyed: true, .. }) => Err("a destroyed version"),
                    Some(Metadata { deletion_time: Some(time), .. }) if data.is_none() && !time.is_empty() => Err("a deleted version"),
                    Some(_) | None => data.ok_or("no secret value"),
                };
                value.map(|value| Some(SecretVersion { value, version: found.map(|number| number.to_string()) })).map_err(|defect| unusable(defect, version.or(found)))
            }
            Entry { data: None, errors } if is_missing && errors.is_empty() => Ok(None),
            Entry { data: None, .. } if is_missing => Err(response.refused(Status::Absent.into())),
            Entry { data: None, .. } => Err(unusable("no secret value", version)),
        }
    }
}
