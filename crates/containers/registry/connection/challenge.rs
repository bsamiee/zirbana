use std::collections::BTreeSet;

use base64::{Engine, engine::general_purpose::STANDARD};
use http::StatusCode;
use http::header::{HeaderValue, InvalidHeaderValue, WWW_AUTHENTICATE};
use http_auth::{ChallengeRef, parse_challenges};
use itertools::Itertools;
use oci_client::token_cache::RegistryToken;
use oci_client::transport::{BoxError, Response};
use reqwest::Url;
use secrecy::ExposeSecret;

use crate::connection::{Registry, Session};
use crate::credentials::Credential;
use crate::errors::RegistryError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Challenge {
    Basic,
    Bearer { realm: Url, service: Option<String>, scopes: BTreeSet<String> },
}

impl Challenge {
    pub(super) fn read(answer: &Response) -> Option<Self> {
        let offered = answer.headers().get_all(WWW_AUTHENTICATE).iter().filter_map(|header| parse_challenges(header.to_str().ok()?).ok()).flatten();
        offered.filter_map(|challenge| Self::new(&challenge)).max()
    }

    fn new(challenge: &ChallengeRef<'_>) -> Option<Self> {
        let parameter = |name: &str| challenge.params.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.to_unescaped());
        match challenge.scheme.to_ascii_lowercase().as_str() {
            "basic" => Some(Self::Basic),
            "bearer" => {
                let scopes = parameter("scope").map_or_default(|scopes| scopes.split_whitespace().map(str::to_owned).collect());
                Some(Self::Bearer { realm: parameter("realm")?.parse().ok()?, service: parameter("service"), scopes })
            }
            _ => None,
        }
    }

    pub(super) fn joined(self, earlier: Option<&Self>) -> Self {
        match (self, earlier) {
            (Self::Bearer { realm, service, scopes }, Some(Self::Bearer { scopes: earlier, .. })) => Self::Bearer { realm, service, scopes: &scopes | earlier },
            (offered, _) => offered,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Registry {
    pub(super) async fn authorization(&self, Session { login, challenge, .. }: &Session) -> Result<Option<HeaderValue>, BoxError> {
        let (realm, service, scopes) = match challenge {
            None => return Ok(None),
            Some(Challenge::Basic) => {
                let encoded = login.as_ref().map(Credential::basic).map(|(user, password)| STANDARD.encode(format!("{user}:{password}")));
                return Ok(encoded.map(|encoded| sensitive("Basic", &encoded)).transpose()?);
            }
            Some(Challenge::Bearer { realm, service, scopes }) => (realm, service, scopes),
        };
        if (self.origin.scheme(), realm.scheme()) == ("https", "http") {
            return Err(RegistryError::UnencryptedTokenService { host: self.host.clone(), realm: Box::new(realm.clone()) }.into());
        }
        let service = service.iter().map(|service| ("service", service.as_str()));
        let reading = || self.signing.get(realm.clone()).query(&service.clone().chain(scopes.iter().map(|scope| ("scope", scope.as_str()))).collect::<Vec<_>>());
        let asking = match login {
            None => reading(),
            Some(Credential::Password(user, password)) => reading().basic_auth(user, Some(password.expose_secret())),
            Some(Credential::Identity(token)) => {
                let scope = scopes.iter().join(" ");
                let grant = [("grant_type", "refresh_token"), ("client_id", env!("CARGO_PKG_NAME")), ("refresh_token", token.expose_secret()), ("scope", scope.as_str())];
                self.signing.post(realm.clone()).form(&grant.into_iter().filter(|(_, value)| !value.is_empty()).chain(service.clone()).collect::<Vec<_>>())
            }
        };
        let answer = asking.send().await?;
        match answer.status() {
            StatusCode::OK => Ok(Some(sensitive("Bearer", answer.json::<RegistryToken>().await?.token())?)),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Ok(None),
            status => Err(RegistryError::TokenService { host: self.host.clone(), realm: Box::new(realm.clone()), status }.into()),
        }
    }
}

pub(super) fn sensitive(scheme: &str, secret: &str) -> Result<HeaderValue, InvalidHeaderValue> {
    let mut header = HeaderValue::try_from(format!("{scheme} {secret}"))?;
    header.set_sensitive(true);
    Ok(header)
}
