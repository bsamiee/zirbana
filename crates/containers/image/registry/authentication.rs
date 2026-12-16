use core::iter;

use http::header::{HeaderName, HeaderValue, ToStrError, WWW_AUTHENTICATE};
use http::{Response, StatusCode};
use http_auth::{ChallengeParser, ChallengeRef, parser};
use itertools::Itertools as _;
use oci_spec::OciSpecError;
use oci_spec::distribution::Reference;
use oci_spec::image::Digest;
use secrecy::SecretString;
use serde::Deserialize;
use url::{ParseError, Url};
use zirbana_document::Registry;

use crate::acquisition::{Authenticated, RegistryAuth};
use crate::registry::{AuthConfig, Credential};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Authorization<'held> {
    Basic { credential: &'held Credential },
    Bearer { token: SecretString, url: Url, credential: Option<&'held Credential> },
}

#[derive(Debug, Clone)]
pub enum Ask<'held> {
    Manifest { authorization: Option<Authorization<'held>> },
    Token { url: Url, credential: Option<&'held Credential> },
}

#[derive(Debug, Clone)]
pub enum Next<'held> {
    Ask(Ask<'held>),
    Authenticated(Authenticated),
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Unparsed<'headers> {
    #[error("{0}")]
    Challenge(parser::Error<'headers>),
    #[error("its realm `{realm}` is no URL")]
    Realm { realm: String, source: ParseError },
    #[error("it is no visible ASCII text")]
    Text(#[source] ToStrError),
}

#[derive(Debug)]
pub enum Unread<'headers> {
    Digestless { header: HeaderName },
    Undigested { found: String, source: OciSpecError },
    Unchallenged { broken: Vec<Unparsed<'headers>> },
    Undecoded { source: serde_path_to_error::Error<serde_json::Error> },
    Status,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn read_answer<'held, 'answer, B>(reference: &Reference, config: &'held AuthConfig, asked: &Ask<'held>, answer: &'answer Response<B>) -> Result<Next<'held>, Unread<'answer>>
where B: AsRef<[u8]> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Granted {
        Token { token: SecretString },
        Access { access_token: SecretString },
    }
    let (host, headers) = (Registry::from(reference), answer.headers());
    let held = config.auths.get(&host);
    let pulled = |sent: Option<&Credential>| -> Result<Next<'held>, Unread<'answer>> {
        let stated = HeaderName::from_static("docker-content-digest");
        let found = match (reference.digest(), headers.get(&stated).map(HeaderValue::to_str)) {
            (Some(found), _) | (None, Some(Ok(found))) => Ok(found),
            (None, None | Some(Err(ToStrError { .. }))) => Err(Unread::Digestless { header: stated }),
        }?;
        let digest = found.parse::<Digest>().map_err(|source| Unread::Undigested { found: found.to_owned(), source })?;
        let signer = sent.map(|credential| RegistryAuth { host: host.clone(), credential: credential.clone() });
        Ok(Next::Authenticated(match signer {
            None => Authenticated::Anonymous { digest },
            Some(signer) => Authenticated::Signed { digest, signer },
        }))
    };
    let refused = |url: Option<&Url>, sent: Option<&Credential>| -> Result<Next<'held>, Unread<'answer>> {
        match (sent, held, url) {
            (Some(_), _, _) => Err(Unread::Status),
            (None, None, _) => Ok(Next::Authenticated(Authenticated::Unauthorized { host: host.clone() })),
            (None, Some(credential), Some(at)) => Ok(Next::Ask(Ask::Token { url: at.clone(), credential: Some(credential) })),
            (None, Some(credential), None) => Ok(Next::Ask(Ask::Manifest { authorization: Some(Authorization::Basic { credential }) })),
        }
    };
    let challenged = || -> Result<Next<'held>, Unread<'answer>> {
        let (texts, untexted): (Vec<&str>, Vec<ToStrError>) = headers.get_all(WWW_AUTHENTICATE).iter().map(HeaderValue::to_str).partition_result();
        let (parsed, unparsed): (Vec<ChallengeRef<'_>>, Vec<parser::Error<'_>>) = texts.into_iter().flat_map(ChallengeParser::new).partition_result();
        let realms = parsed.iter().filter(|challenge| challenge.scheme.eq_ignore_ascii_case("Bearer")).filter_map(|challenge| {
            let realm = challenge.params.iter().find(|(name, _)| name.eq_ignore_ascii_case("realm"))?.1.to_unescaped();
            let scoped = challenge.params.iter().filter(|(name, _)| name.eq_ignore_ascii_case("service") || name.eq_ignore_ascii_case("scope"));
            Some(Url::parse_with_params(&realm, scoped.map(|(name, value)| (*name, value.to_unescaped()))).map_err(|source| Unparsed::Realm { realm, source }))
        });
        let (urls, unrealmed): (Vec<Url>, Vec<Unparsed<'_>>) = realms.partition_result();
        let basic = parsed.iter().any(|challenge| challenge.scheme.eq_ignore_ascii_case("Basic"));
        match (urls.into_iter().next(), basic) {
            (Some(url), _) => Ok(Next::Ask(Ask::Token { url, credential: None })),
            (None, true) => refused(None, None),
            (None, false) => {
                let broken = iter::chain(untexted.into_iter().map(Unparsed::Text), unparsed.into_iter().map(Unparsed::Challenge)).chain(unrealmed);
                Err(Unread::Unchallenged { broken: broken.collect() })
            }
        }
    };
    match (asked, answer.status()) {
        (Ask::Token { url, credential }, StatusCode::OK) => {
            let granted: Granted = zirbana_document::read(answer.body().as_ref()).map_err(|source| Unread::Undecoded { source })?;
            let (Granted::Token { token } | Granted::Access { access_token: token }) = granted;
            Ok(Next::Ask(Ask::Manifest { authorization: Some(Authorization::Bearer { token, url: url.clone(), credential: *credential }) }))
        }
        (Ask::Manifest { authorization: None }, StatusCode::OK) => pulled(None),
        (Ask::Manifest { authorization: Some(Authorization::Basic { credential }) }, StatusCode::OK) => pulled(Some(*credential)),
        (Ask::Manifest { authorization: Some(Authorization::Bearer { token: _, url: _, credential }) }, StatusCode::OK) => pulled(*credential),
        (Ask::Manifest { authorization: None }, StatusCode::UNAUTHORIZED) => challenged(),
        (Ask::Manifest { authorization: None }, StatusCode::FORBIDDEN) => refused(None, None),
        (Ask::Manifest { authorization: Some(Authorization::Bearer { token: _, url, credential }) } | Ask::Token { url, credential }, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) =>
            refused(Some(url), *credential),
        (
            Ask::Manifest { authorization: None | Some(Authorization::Basic { credential: _ } | Authorization::Bearer { token: _, url: _, credential: _ }) } | Ask::Token { url: _, credential: _ },
            _,
        ) => Err(Unread::Status),
    }
}
