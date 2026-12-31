use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use instant_acme::{AuthorizationStatus, ChallengeHandle, ChallengeStatus, ChallengeType, Error, Identifier, NewOrder, OrderStatus, RetryPolicy};
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use rcgen::{CertificateParams, DistinguishedName};
use reqwest::StatusCode;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::Account;
use super::errors::{Problem, RequestError};
use super::renewal::CertificateId;
use crate::certificate::{Certificate, CertificateError, PrivateKey};
use crate::names::Domain;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Order {
    pub names: NEBTreeSet<Domain>,
    pub profile: Option<String> = None,
    pub replaces: Option<CertificateId> = None,
    pub url: Option<String> = None,
    pub proofs: BTreeMap<Domain, BTreeSet<String>> = BTreeMap::new(),
}

#[derive(Debug)]
#[must_use]
pub enum Progress {
    Next(Order),
    Wait { until: Option<Timestamp> },
    Issued(Certificate),
    Ended(RequestError),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Account {
    pub async fn advance(&self, order: &Order, key: &PrivateKey, within: Duration) -> Result<Progress, RequestError> {
        let Some(url) = &order.url else { return self.place(order).await.map(Progress::Next) };
        let mut session = match self.session.order(url.clone()).await.map_err(RequestError::from) {
            Err(refusal) if matches!(refusal.kind(), ErrorKind::InvalidInput | ErrorKind::NotFound | ErrorKind::PermissionDenied) => return Ok(Progress::Ended(refusal)),
            session => session?,
        };
        let mut proofs = order.proofs.clone();
        let recording = each_unanswered(&mut session, async |domain, challenge| {
            proofs.entry(domain).or_default().insert(challenge.key_authorization()?.dns_value());
            Ok(())
        });
        recording.await?;
        if proofs != order.proofs {
            return Ok(Progress::Next(Order { proofs, ..order.clone() }));
        }
        match issued(&mut session, &order.names, key, within).await {
            Ok(chain) => Ok(Progress::Issued([chain.as_str(), key.expose_secret()].join("\n").parse()?)),
            Err(RequestError::Protocol(Error::Timeout(next))) => {
                let left = next.map(|next| Instant::from_std(next).saturating_duration_since(Instant::now()));
                Ok(Progress::Wait { until: left.map(|left| Timestamp::now() + left) })
            }
            Err(error @ RequestError::Unanswered(_)) => Err(error),
            Err(error) => match session.refresh().await.map(|state| state.status) {
                Ok(OrderStatus::Invalid) => failure(&mut session).await.map(Progress::Ended),
                Ok(OrderStatus::Pending | OrderStatus::Ready | OrderStatus::Processing | OrderStatus::Valid) | Err(_) => Err(error),
            },
        }
    }

    async fn place(&self, order: &Order) -> Result<Order, RequestError> {
        let names = order.names.iter().map(|name| Identifier::Dns(name.to_string())).collect::<Vec<_>>();
        let contents = order.profile.iter().fold(NewOrder::new(&names), |contents, profile| contents.profile(profile));
        let contents = order.replaces.iter().fold(contents, |contents, former| contents.replaces(former.into()));
        match self.session.new_order(&contents).await.map_err(RequestError::from) {
            Err(refusal) if order.replaces.is_some() && refusal.rejects_replacement() => Ok(Order { replaces: None, ..order.clone() }),
            placed => Ok(Order { url: Some(placed?.url().to_owned()), ..order.clone() }),
        }
    }
}

async fn each_unanswered(session: &mut instant_acme::Order, mut act: impl AsyncFnMut(Domain, ChallengeHandle<'_>) -> Result<(), RequestError>) -> Result<(), RequestError> {
    if session.state().status != OrderStatus::Pending {
        return Ok(());
    }
    let mut authorizations = session.authorizations();
    while let Some(authorization) = authorizations.next().await {
        let mut authorization = authorization?;
        if authorization.status == AuthorizationStatus::Pending {
            let domain = authorization.identifier().identifier.authorized(false).to_string().parse::<Domain>()?;
            let challenge = authorization.challenge(ChallengeType::Dns01).ok_or_else(|| RequestError::Unsupported(format!("proof by DNS for {domain}")))?;
            if challenge.status == ChallengeStatus::Pending {
                act(domain, challenge).await?;
            }
        }
    }
    Ok(())
}

async fn issued(session: &mut instant_acme::Order, names: &NEBTreeSet<Domain>, key: &PrivateKey, within: Duration) -> Result<String, RequestError> {
    let deadline = Instant::now() + within;
    let patience = || RetryPolicy::new().backoff(1.2).timeout(deadline.saturating_duration_since(Instant::now()));
    if session.state().status == OrderStatus::Pending {
        each_unanswered(session, async |_, mut challenge| Ok(challenge.set_ready().await?)).await?;
        session.poll_ready(&patience()).await?;
    }
    if session.state().status == OrderStatus::Ready {
        let mut contents = CertificateParams::new(names.iter().map(Domain::to_string).collect::<Vec<_>>()).map_err(CertificateError::from)?;
        contents.distinguished_name = DistinguishedName::new();
        session.finalize_csr(contents.serialize_request(&key.pair()?).map_err(CertificateError::from)?.der()).await?;
    }
    match session.certificate().await? {
        Some(chain) => Ok(chain),
        None => Ok(session.poll_certificate(&patience()).await?),
    }
}

async fn failure(session: &mut instant_acme::Order) -> Result<RequestError, RequestError> {
    let reason = session.state().error.clone();
    let (mut authorizations, mut names) = (session.authorizations(), BTreeMap::new());
    while let Some(authorization) = authorizations.next().await {
        let authorization = authorization?;
        if let Some(problem) = authorization.challenges.iter().find_map(|challenge| challenge.error.clone()) {
            names.insert(authorization.identifier().to_string().parse()?, problem.into());
        }
    }
    let problem = match reason {
        _ if !names.is_empty() => Problem { kind: None, detail: "it did not find every proof".to_owned() },
        Some(problem) => problem.into(),
        None => return Ok(RequestError::Expired),
    };
    Ok(RequestError::Refused { status: StatusCode::BAD_REQUEST, problem, names, retry_at: None })
}
