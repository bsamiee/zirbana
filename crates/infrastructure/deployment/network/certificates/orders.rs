use core::fmt::Display;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::ErrorKind;

use futures::future::join_all;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeSet, NonEmptyIterator};
use zirbana::provider::DnsZone;
use zirbana::route::Issuance;
use zirbana_certificates::acme::{self, CertificateId, Order};
use zirbana_certificates::{Certificate, Domain, PrivateKey, SubjectName};
use zirbana_dns::challenges::ChallengeLocation;
use zirbana_dns::name_servers::resolver;
use zirbana_dns::{Progress, ZoneClient};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::procedure::{Cause, Next, Obstacle, Undo, Until};
use zirbana_provisioning::resources::Resource;

use super::{Alias, Enrollment};
use crate::errors::refused;
use crate::host::ownership;
use crate::state::work::Infrastructure;
use crate::state::work::certificates::{CertificateRequest, Issuer, KeyMaterial, OrderOutcome, OrderProgress, Proof};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const INTERVAL: SignedDuration = SignedDuration::from_secs(5);

const PATIENCE: SignedDuration = SignedDuration::from_mins(10);

const PAUSE: SignedDuration = SignedDuration::from_mins(1);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STAGES]

impl Enrollment<'_> {
    pub(super) async fn order(&self, names: Option<&NEBTreeSet<SubjectName>>, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Certificate, DeploymentError> {
        let request = names.map(|names| self.request(names, step)).transpose()?;
        let first = OrderProgress { order: request.clone(), outcome: request.is_none().then_some(OrderOutcome::Obsolete), .. };
        if step.secrets().is_none() {
            let key = PrivateKey::generate()?;
            step.keep_secrets(CertificateRequest::into_secrets(KeyMaterial::Ordered(key))).await?;
        }
        step.proceed(first, async |step, progress| self.advance(step, progress, request.as_ref()).await, undone).await
    }

    fn request(&self, names: &NEBTreeSet<SubjectName>, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Order, DeploymentError> {
        let address = &step.change.address;
        let Some(CertificateRequest { issuer: Issuer::Public { profile, .. } }) = step.change.work_of::<CertificateRequest>() else { return Err(refused(address, "asks no public authority")) };
        let names = names.clone().into_nonempty_iter().map(|name| match name {
            SubjectName::Dns(domain) => Ok(domain),
            SubjectName::Ip(ip) => Err(refused(address, format!("names {ip}, and a record in DNS proves no address"))),
        });
        Ok(Order { names: names.collect::<Result<_, _>>()?, profile: profile.as_ref().map(ToString::to_string), replaces: self.replaced(step), .. })
    }

    fn replaced(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Option<CertificateId> {
        let state = self.claimed.state();
        let CertificateRequest { issuer: Issuer::Public { .. } } = state.work_of::<CertificateRequest>(&step.change.address)? else { return None };
        CertificateId::try_from(step.secrets_of::<CertificateRequest>()?.certificate()?).ok()
    }

    async fn advance(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, progress: OrderProgress, request: Option<&Order>) -> Result<Next<OrderProgress, Certificate>, DeploymentError> {
        if let Some(until) = progress.not_before.filter(|until| *until > Timestamp::now()) {
            return Ok(waiting(step, progress, Some(until), "it goes on once the pause its last answer asked for is over"));
        }
        let material = step.request.secrets_of::<CertificateRequest>().cloned();
        let order = progress.order.clone().filter(|order| request.is_some_and(|request| request.names == order.names));
        match (progress.outcome.clone(), material, order) {
            (None, Some(KeyMaterial::Issued(_)), _) => Ok(Next::Stage(progress.ended(OrderOutcome::Issued))),
            (None, _, None) => Ok(Next::Stage(progress.ended(OrderOutcome::Obsolete))),
            _ if !progress.is_published() => self.publish(step, progress).await,
            (None, Some(KeyMaterial::Ordered(key)), Some(order)) => self.ask(step, progress, &order, &key).await,
            (Some(OrderOutcome::Issued), Some(KeyMaterial::Issued(certificate)), _) => Ok(Next::Complete(certificate)),
            (None, None, Some(_)) | (Some(OrderOutcome::Issued), ..) => Err(refused(&step.change.address, "records an order without its key, or an issued certificate that it does not hold")),
            (Some(OrderOutcome::Obsolete), ..) if let Some(request) = request => Ok(Next::Stage(OrderProgress { order: Some(request.clone()), .. })),
            (Some(OrderOutcome::Obsolete), ..) => Ok(Next::Undone { reason: "nothing in the definition answers with this certificate any more".to_owned() }),
            (Some(OrderOutcome::Refused(reason)), ..) => Ok(Next::Undone { reason }),
        }
    }

    // --- [AUTHORITY]

    async fn ask(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, progress: OrderProgress, order: &Order, key: &PrivateKey) -> Result<Next<OrderProgress, Certificate>, DeploymentError> {
        let unplaced = order.names.iter().filter(|_| order.url.is_none());
        let located = join_all(unplaced.map(async |domain| self.located(domain, step).await.err())).await;
        if let Some(obstacle) = located.into_iter().flatten().reduce(joined) {
            return obstacle.at(progress);
        }
        let account = self.account().await?;
        step.admit().await?;
        Ok(match step.bounded(account.advance(order, key, Duration::ZERO)).await? {
            Ok(acme::Progress::Next(order)) => match self.proofs(&order, step).await {
                Ok(proofs) => Next::Stage(OrderProgress { order: Some(order), proofs, .. }),
                Err(obstacle) => return obstacle.at(progress),
            },
            Ok(acme::Progress::Wait { until }) => waiting(step, progress, until, "the authority is still working on it"),
            Ok(acme::Progress::Issued(certificate)) => {
                step.keep_secrets(CertificateRequest::into_secrets(KeyMaterial::Issued(certificate))).await?;
                Next::Stage(progress.ended(OrderOutcome::Issued))
            }
            Ok(acme::Progress::Ended(reason)) => Next::Stage(progress.ended(OrderOutcome::Refused(Report::new(reason).to_string()))),
            Err(refusal) if refusal.kind() == ErrorKind::ResourceBusy => waiting(step, progress, Some(refusal.retry_at().unwrap_or_else(|| Timestamp::now() + PAUSE)), Report::new(refusal)),
            Err(error) => return Err(error.into()),
        })
    }

    // --- [PROOFS]

    fn zones(&self) -> BTreeMap<String, &DnsZone> {
        let proven = self.claimed.environment.certificates(self.routes).into_iter().filter_map(|(hostname, issuance)| match issuance {
            Ok(Issuance::Dns(_, zone)) => Some((hostname.as_ref().parse::<Domain>().ok()?.validation_name(), zone)),
            Ok(Issuance::Http(_) | Issuance::Private) | Err(_) => None,
        });
        proven.collect()
    }

    async fn located(&self, domain: &Domain, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(&DnsZone, ZoneClient, ChallengeLocation), Obstacle<DeploymentError>> {
        let record = domain.validation_name();
        let declared = self.zones().remove(&record).ok_or_else(|| DeploymentError::reported(FailureClass::Refused, format!("no zone of the environment takes the proof for {domain}")))?;
        let state = self.claimed.claim.current().await.map_err(DeploymentError::from)?;
        let zone = self.claimed.zone_authority(&state, declared).await?.zone;
        let own = &zone.zone().observed;
        match ChallengeLocation::follow(&resolver().map_err(DeploymentError::from)?, &record).await {
            Ok(location) if own.serves(&location.zone.to_string()) => Ok((declared, zone, location)),
            Ok(ChallengeLocation { name, .. }) => {
                let alias = Alias::proof(domain, declared);
                Err(Obstacle::wait(Until::Action, format_args!("the proof for {domain} would stand at {name}, outside {}. The owner of {domain} has to add {alias}", own.domain)))
            }
            Err(error) => Err(Obstacle::wait(patience(step, None), format_args!("nobody can read yet where the proof for {domain} stands: {}", Report::new(error)))),
        }
    }

    async fn proofs(&self, order: &Order, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Vec<Proof>, Obstacle<DeploymentError>> {
        let owner = ownership::owner(&self.claimed.project);
        let publishing = order.proofs.iter().map(async |(domain, values)| {
            let (declared, zone, location) = self.located(domain, step).await?;
            Ok(Proof { declared: declared.clone(), publication: zone.challenge(owner, &location, values).map_err(DeploymentError::from)? })
        });
        join_all(publishing).await.into_iter().collect()
    }

    async fn publish(&self, step: &Step<'_, Infrastructure, DeploymentError>, progress: OrderProgress) -> Result<Next<OrderProgress, Certificate>, DeploymentError> {
        step.admit().await?;
        let state = self.claimed.claim.current().await?;
        let advancing = progress.proofs.iter().map(async |Proof { declared, publication }| {
            let present = self.claimed.environment.zones().map(|(_, zone)| zone).find(|zone| zone.id() == declared.id());
            let declared = present.unwrap_or(declared);
            let zone = self.claimed.zone_authority(&state, declared).await?.zone;
            let (publication, progress) = zone.advance(zone.carried(publication.clone())).await?;
            Ok::<_, DeploymentError>((Proof { declared: declared.clone(), publication }, progress))
        });
        let (proofs, advanced): (Vec<_>, Vec<_>) = DeploymentError::collected(step.bounded(join_all(advancing)).await?)?.into_iter().unzip();
        let progress = OrderProgress { proofs, ..progress };
        Ok(match advanced.into_iter().collect::<Progress>() {
            Progress::Wait { after, reason, .. } if !progress.is_published() => waiting(step, progress, after.and_then(|after| Timestamp::now().checked_add(after).ok()), Report::new(reason)),
            Progress::Wait { .. } | Progress::Stage | Progress::Done => Next::Stage(progress),
        })
    }
}

// --- [TRANSITIONS]

fn patience(step: &Step<'_, Infrastructure, DeploymentError>, until: Option<Timestamp>) -> Until {
    let now = Timestamp::now();
    let left = until.map_or(INTERVAL, |until| until.duration_since(now).max(INTERVAL));
    let since = step.request.waiting().map_or(now, |waiting| waiting.since);
    if now.duration_since(since) + left <= PATIENCE { Until::After(left.unsigned_abs()) } else { Until::NextRun }
}

fn waiting(step: &Step<'_, Infrastructure, DeploymentError>, progress: OrderProgress, until: Option<Timestamp>, reason: impl Display) -> Next<OrderProgress, Certificate> {
    Next::Wait { stage: OrderProgress { not_before: until, ..progress }, until: patience(step, until), reason: reason.to_string() }
}

fn joined(one: Obstacle<DeploymentError>, other: Obstacle<DeploymentError>) -> Obstacle<DeploymentError> {
    match (one, other) {
        (Obstacle::Wait { until, reason }, Obstacle::Wait { until: next, reason: more }) => Obstacle::wait(if until == Until::Action { until } else { next }, format_args!("{reason}\n{more}")),
        (failure @ Obstacle::Failure(_), _) | (_, failure @ Obstacle::Failure(_)) => failure,
    }
}

fn undone(progress: OrderProgress, cause: Cause<'_, DeploymentError>) -> Undo<OrderProgress> {
    match cause {
        Cause::Failed(error) if !matches!(error.class(), FailureClass::Refused | FailureClass::Defect) => Undo::Irreversible,
        _ if progress.outcome.is_some() => Undo::Stage(progress),
        _ if progress.proofs.is_empty() => Undo::Nothing,
        _ => Undo::Stage(progress.ended(OrderOutcome::Refused(cause.to_string()))),
    }
}
