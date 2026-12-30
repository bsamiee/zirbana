use base64::{Engine, engine::general_purpose::STANDARD};
use http::StatusCode;
use http::header::{HeaderValue, InvalidHeaderValue, WWW_AUTHENTICATE};
use http_auth::{ChallengeRef, parse_challenges};
use oci_client::transport::{BoxError, Response};
use reqwest::Url;
use secrecy::ExposeSecret;
use serde::Deserialize;

use crate::connection::Registry;
use crate::credentials::Credential;
use crate::errors::RegistryError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) enum Challenge {
    Basic,
    Bearer { realm: Url, service: Option<String>, scope: Option<String> },
}

impl Challenge {
    pub(super) fn read(answer: &Response) -> Option<Self> {
        let offered = answer.headers().get_all(WWW_AUTHENTICATE).iter().filter_map(|header| parse_challenges(header.to_str().ok()?).ok()).flatten();
        offered.filter_map(|challenge| Self::new(&challenge)).min_by_key(|challenge| matches!(challenge, Self::Basic))
    }

    fn new(challenge: &ChallengeRef<'_>) -> Option<Self> {
        let parameter = |name: &str| challenge.params.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.to_unescaped());
        match challenge.scheme.to_ascii_lowercase().as_str() {
            "basic" => Some(Self::Basic),
            "bearer" => Some(Self::Bearer { realm: parameter("realm")?.parse().ok()?, service: parameter("service"), scope: parameter("scope") }),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
struct Issued {
    token: Option<String>,
    access_token: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Registry {
    pub(super) async fn authorization(&self, challenge: &Challenge, login: Option<&Credential>) -> Result<HeaderValue, BoxError> {
        let (realm, service, scope) = match challenge {
            Challenge::Basic => {
                let (user, password) = login.map_or(("", ""), Credential::basic);
                return Ok(sensitive("Basic", &STANDARD.encode(format!("{user}:{password}")))?);
            }
            Challenge::Bearer { realm, .. } if (self.origin.scheme(), realm.scheme()) == ("https", "http") =>
                return Err(RegistryError::UnencryptedTokenService { host: self.host.clone(), realm: Box::new(realm.clone()) }.into()),
            Challenge::Bearer { realm, service, scope } => (realm, service.as_deref().map(|service| ("service", service)), scope.as_deref()),
        };
        let reading = || {
            let scopes = scope.into_iter().flat_map(str::split_whitespace).map(|scope| ("scope", scope));
            self.signing.get(realm.clone()).query(&service.into_iter().chain(scopes).collect::<Vec<_>>())
        };
        let asking = match login {
            None => reading(),
            Some(Credential::Password(user, password)) => reading().basic_auth(user, Some(password.expose_secret())),
            Some(Credential::Identity(token)) => {
                let grant = [("grant_type", "refresh_token"), ("client_id", env!("CARGO_PKG_NAME")), ("refresh_token", token.expose_secret())];
                self.signing.post(realm.clone()).form(&grant.into_iter().chain(service).chain(scope.map(|scope| ("scope", scope))).collect::<Vec<_>>())
            }
        };
        let answer = asking.send().await?;
        match answer.status() {
            StatusCode::OK => {
                let Issued { token, access_token } = answer.json().await?;
                Ok(sensitive("Bearer", &token.or(access_token).unwrap_or_default())?)
            }
            status => Err(RegistryError::TokenService { host: self.host.clone(), realm: Box::new(realm.clone()), status }.into()),
        }
    }
}

pub(super) fn sensitive(scheme: &str, secret: &str) -> Result<HeaderValue, InvalidHeaderValue> {
    let mut header = HeaderValue::try_from(format!("{scheme} {secret}"))?;
    header.set_sensitive(true);
    Ok(header)
}
