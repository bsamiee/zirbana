use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use instant_acme::{AuthorizationStatus, ChallengeHandle, ChallengeStatus, ChallengeType, Error, Identifier, NewOrder, OrderStatus, RetryPolicy};
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use rcgen::{CertificateParams, CertificateSigningRequest, DistinguishedName};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::Account;
use super::errors::RequestError;
use super::renewal::CertificateId;
use crate::certificate::{Certificate, CertificateError, PrivateKey};
use crate::names::Domain;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrderRequest {
    pub names: NEBTreeSet<Domain>,
    pub profile: Option<String> = None,
    pub replaces: Option<CertificateId> = None,
}

impl OrderRequest {
    fn signing_request(&self, key: &PrivateKey) -> Result<CertificateSigningRequest, CertificateError> {
        let mut contents = CertificateParams::new(self.names.iter().map(Domain::to_string).collect::<Vec<_>>())?;
        contents.distinguished_name = DistinguishedName::new();
        Ok(contents.serialize_request(&key.pair()?)?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::From)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Order {
    #[from]
    Requested(OrderRequest),
    #[non_exhaustive]
    Placed { request: OrderRequest, url: String, proofs: BTreeMap<Domain, BTreeSet<String>> },
}

impl Order {
    #[must_use]
    pub const fn request(&self) -> &OrderRequest {
        let (Self::Requested(request) | Self::Placed { request, .. }) = self;
        request
    }

    #[must_use]
    pub fn proofs(&self) -> &BTreeMap<Domain, BTreeSet<String>> {
        static NONE: BTreeMap<Domain, BTreeSet<String>> = BTreeMap::new();
        match self {
            Self::Requested(_) => &NONE,
            Self::Placed { proofs, .. } => proofs,
        }
    }

    fn recording(&self, required: &BTreeMap<Domain, BTreeSet<String>>) -> Option<Self> {
        let mut next = self.clone();
        let Self::Placed { proofs, .. } = &mut next else { return None };
        required.iter().for_each(|(domain, values)| proofs.entry(domain.clone()).or_default().extend(values.iter().cloned()));
        (next != *self).then_some(next)
    }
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
    pub async fn advance<E: From<RequestError>>(
        &self,
        order: &Order,
        key: &PrivateKey,
        within: Duration,
        publish: impl AsyncFnOnce(&BTreeMap<Domain, BTreeSet<String>>) -> Result<(), E>,
    ) -> Result<Progress, E> {
        let Order::Placed { request, url, .. } = order else { return Ok(Progress::Next(self.place(order.request()).await?)) };
        match self.session.order(url.clone()).await.map_err(RequestError::from) {
            Ok(mut session) => {
                let required = required(&mut session).await?;
                match order.recording(&required) {
                    Some(next) => Ok(Progress::Next(next)),
                    None => {
                        if !required.is_empty() {
                            publish(order.proofs()).await?;
                        }
                        Ok(conclude(&mut session, request, key, within).await?)
                    }
                }
            }
            Err(refusal) if matches!(refusal.kind(), ErrorKind::InvalidInput | ErrorKind::NotFound | ErrorKind::PermissionDenied) => Ok(Progress::Ended(refusal)),
            Err(error) => Err(error.into()),
        }
    }

    async fn place(&self, request: &OrderRequest) -> Result<Order, RequestError> {
        let names = request.names.iter().map(|name| Identifier::Dns(name.to_string())).collect::<Vec<_>>();
        let contents = request.profile.iter().fold(NewOrder::new(&names), |contents, profile| contents.profile(profile));
        let contents = request.replaces.iter().fold(contents, |contents, former| contents.replaces(former.into()));
        match self.session.new_order(&contents).await.map_err(RequestError::from) {
            Ok(order) => Ok(Order::Placed { request: request.clone(), url: order.url().to_owned(), proofs: BTreeMap::new() }),
            Err(refusal) if request.replaces.is_some() && refusal.rejects_replacement() => Ok(OrderRequest { replaces: None, ..request.clone() }.into()),
            Err(error) => Err(error),
        }
    }
}

async fn each_unanswered(session: &mut instant_acme::Order, mut act: impl AsyncFnMut(Domain, ChallengeHandle<'_>) -> Result<(), RequestError>) -> Result<(), RequestError> {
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

async fn required(session: &mut instant_acme::Order) -> Result<BTreeMap<Domain, BTreeSet<String>>, RequestError> {
    let mut proofs = BTreeMap::<Domain, BTreeSet<String>>::new();
    if session.state().status == OrderStatus::Pending {
        each_unanswered(session, async |domain, challenge| {
            proofs.entry(domain).or_default().insert(challenge.key_authorization().dns_value());
            Ok(())
        })
        .await?;
    }
    Ok(proofs)
}

async fn conclude(session: &mut instant_acme::Order, request: &OrderRequest, key: &PrivateKey, within: Duration) -> Result<Progress, RequestError> {
    match chain(session, request, key, within).await {
        Ok(chain) => Ok(Progress::Issued([chain.as_str(), key.expose_secret()].join("\n").parse()?)),
        Err(RequestError::Protocol(Error::Timeout(next))) => {
            let left = next.map(|next| Instant::from_std(next).saturating_duration_since(Instant::now()));
            Ok(Progress::Wait { until: left.map(|left| Timestamp::now() + left) })
        }
        Err(error @ RequestError::Unanswered(_)) => Err(error),
        Err(error) => match session.refresh().await.map(|state| state.status) {
            Ok(OrderStatus::Invalid) => failure(session).await.map(Progress::Ended),
            Ok(OrderStatus::Pending | OrderStatus::Ready | OrderStatus::Processing | OrderStatus::Valid) | Err(_) => Err(error),
        },
    }
}

async fn chain(session: &mut instant_acme::Order, request: &OrderRequest, key: &PrivateKey, within: Duration) -> Result<String, RequestError> {
    let deadline = Instant::now() + within;
    let patience = || RetryPolicy::new().backoff(1.2).timeout(deadline.saturating_duration_since(Instant::now()));
    if session.state().status == OrderStatus::Pending {
        each_unanswered(session, async |_, mut challenge| Ok(challenge.set_ready().await?)).await?;
        session.poll_ready(&patience()).await?;
    }
    if session.state().status == OrderStatus::Ready {
        session.finalize_csr(request.signing_request(key)?.der()).await?;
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
    Ok(match reason {
        _ if !names.is_empty() => RequestError::Unproven { names },
        Some(problem) => RequestError::Failed(problem.into()),
        None => RequestError::Expired,
    })
}
