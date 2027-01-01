use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use instant_acme::{AuthorizationStatus, ChallengeStatus, ChallengeType, Error, Identifier, NewOrder, OrderStatus, Problem, RetryPolicy, Subproblem};
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use rcgen::{CertificateParams, DistinguishedName};
use reqwest::StatusCode;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::Account;
use super::errors::{ProblemKind, RequestError};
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
        match proceed(&mut session, order, key, within).await {
            Err(RequestError::Protocol(Error::Timeout(next))) => {
                let left = next.map(|next| Instant::from_std(next).saturating_duration_since(Instant::now()));
                Ok(Progress::Wait { until: left.map(|left| Timestamp::now() + left) })
            }
            Err(error @ RequestError::Unanswered(_)) => Err(error),
            Err(error) => match session.refresh().await.map(|state| state.status) {
                Ok(OrderStatus::Invalid) => failure(&mut session).await.map(Progress::Ended),
                Ok(OrderStatus::Pending | OrderStatus::Ready | OrderStatus::Processing | OrderStatus::Valid) | Err(_) => Err(error),
            },
            progress => progress,
        }
    }

    async fn place(&self, order: &Order) -> Result<Order, RequestError> {
        let names = order.names.iter().map(|name| Identifier::Dns(name.to_string())).collect::<Vec<_>>();
        let contents = order.profile.iter().fold(NewOrder::new(&names), |contents, profile| contents.profile(profile));
        let contents = order.replaces.iter().fold(contents, |contents, former| contents.replaces(former.into()));
        let is_rejected = |refusal: &RequestError| {
            matches!(refusal, RequestError::Protocol(Error::Other(_)) | RequestError::Unsupported(_))
                || refusal.is_refused_as(&[ProblemKind::AlreadyReplaced, ProblemKind::Malformed, ProblemKind::Unauthorized])
        };
        match self.session.new_order(&contents).await.map_err(RequestError::from) {
            Err(refusal) if order.replaces.is_some() && is_rejected(&refusal) => Ok(Order { replaces: None, ..order.clone() }),
            placed => Ok(Order { url: Some(placed?.url().to_owned()), ..order.clone() }),
        }
    }
}

async fn proceed(session: &mut instant_acme::Order, order: &Order, key: &PrivateKey, within: Duration) -> Result<Progress, RequestError> {
    let deadline = Instant::now() + within;
    let patience = || RetryPolicy::new().backoff(1.2).timeout(deadline.saturating_duration_since(Instant::now()));
    if session.state().status == OrderStatus::Pending {
        let proofs = prove(session, &order.proofs).await?;
        if proofs != order.proofs {
            return Ok(Progress::Next(Order { proofs, ..order.clone() }));
        }
        session.poll_ready(&patience()).await?;
    }
    if session.state().status == OrderStatus::Ready {
        let mut contents = CertificateParams::new(order.names.iter().map(Domain::to_string).collect::<Vec<_>>()).map_err(CertificateError::from)?;
        contents.distinguished_name = DistinguishedName::new();
        session.finalize_csr(contents.serialize_request(&key.pair()?).map_err(CertificateError::from)?.der()).await?;
    }
    let chain = match session.certificate().await? {
        Some(chain) => chain,
        None => session.poll_certificate(&patience()).await?,
    };
    Ok(Progress::Issued([chain.as_str(), key.expose_secret()].join("\n").parse()?))
}

async fn prove(session: &mut instant_acme::Order, published: &BTreeMap<Domain, BTreeSet<String>>) -> Result<BTreeMap<Domain, BTreeSet<String>>, RequestError> {
    let (mut authorizations, mut proofs) = (session.authorizations(), published.clone());
    while let Some(authorization) = authorizations.next().await {
        let mut authorization = authorization?;
        if authorization.status == AuthorizationStatus::Pending {
            let domain = authorization.identifier().identifier.authorized(false).to_string().parse::<Domain>()?;
            let mut challenge = authorization.challenge(ChallengeType::Dns01).ok_or_else(|| RequestError::Unsupported(format!("proof by DNS for {domain}")))?;
            let is_unpublished = proofs.entry(domain).or_default().insert(challenge.key_authorization()?.dns_value());
            if challenge.status == ChallengeStatus::Pending && !is_unpublished {
                challenge.set_ready().await?;
            }
        }
    }
    Ok(proofs)
}

async fn failure(session: &mut instant_acme::Order) -> Result<RequestError, RequestError> {
    let reason = session.state().error.clone();
    let (mut authorizations, mut subproblems) = (session.authorizations(), Vec::new());
    while let Some(authorization) = authorizations.next().await {
        let authorization = authorization?;
        let problem = authorization.challenges.iter().find_map(|challenge| challenge.error.clone());
        subproblems.extend(problem.map(|Problem { r#type, detail, .. }| Subproblem { identifier: Some(Identifier::Dns(authorization.identifier().to_string())), r#type, detail }));
    }
    let problem = match reason {
        _ if !subproblems.is_empty() => Problem { r#type: None, detail: Some("it did not find every proof".to_owned()), status: None, subproblems },
        Some(problem) => problem,
        None => return Ok(RequestError::Expired),
    };
    Ok(RequestError::Refused { status: StatusCode::BAD_REQUEST, problem, retry_at: None })
}
