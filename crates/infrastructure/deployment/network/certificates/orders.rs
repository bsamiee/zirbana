use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::ErrorKind;

use futures::future::join_all;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeSet, NonEmptyIterator};
use zirbana::provider::DnsZone;
use zirbana::route::Issuance;
use zirbana_certificates::acme::{self, CertificateId, Order, OrderRequest, RequestError};
use zirbana_certificates::{Certificate, Domain, PrivateKey, SubjectName};
use zirbana_dns::challenges::ChallengeLocation;
use zirbana_dns::name_servers::resolver;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::procedure::{Cause, Next, Undo, Until};

use super::{Alias, Enrollment};
use crate::errors::refused;
use crate::host::ownership;
use crate::network::ingress::moves::{Authority, Turn};
use crate::state::work::certificates::{CertificateRequest, Issuer, KeyMaterial, OrderOutcome, OrderProgress, OrderStage, Proof};
use crate::state::work::{Infrastructure, Resource, Settled};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const INTERVAL: SignedDuration = SignedDuration::from_secs(5);

const PATIENCE: SignedDuration = SignedDuration::from_mins(10);

const PAUSE: SignedDuration = SignedDuration::from_mins(1);

const UNDECLARED: &str = "nothing in the definition answers with this certificate any more";

// --- [TYPES] ---------------------------------------------------------------------------

struct Obstacle {
    needs_owner: bool,
    reason: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STAGES]

impl Enrollment<'_> {
    pub(super) async fn order(&self, names: Option<&NEBTreeSet<SubjectName>>, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Certificate, DeploymentError> {
        let request = names.map(|names| self.request(names, step)).transpose()?;
        let first = match &request {
            Some(request) => OrderStage::Ordering(request.clone().into()),
            None => OrderStage::Withdrawing { proofs: Vec::new(), outcome: OrderOutcome::Refused(UNDECLARED.to_owned()) },
        };
        if step.secrets().is_none() {
            let key = PrivateKey::generate()?;
            step.keep_secrets(CertificateRequest::into_secrets(KeyMaterial::Ordered(key))).await?;
        }
        step.proceed(OrderProgress::from(first), async |step, progress| self.advance(step, progress, request.as_ref()).await, undone).await
    }

    fn request(&self, names: &NEBTreeSet<SubjectName>, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<OrderRequest, DeploymentError> {
        let address = &step.change.address;
        let Some(CertificateRequest { issuer: Issuer::Public { profile, .. } }) = CertificateRequest::work(&step.change.work) else { return Err(refused(address, "asks no public authority")) };
        let names = names.clone().into_nonempty_iter().map(|name| match name {
            SubjectName::Dns(domain) => Ok(domain),
            SubjectName::Ip(ip) => Err(refused(address, format!("names {ip}, and a record in DNS proves no address"))),
        });
        Ok(OrderRequest { names: names.collect::<Result<_, _>>()?, profile: profile.as_ref().map(ToString::to_string), replaces: self.replaced(step) })
    }

    fn replaced(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Option<CertificateId> {
        let state = self.claim.state();
        let CertificateRequest { issuer: Issuer::Public { .. } } = CertificateRequest::work(state.work(&step.change.address)?)? else { return None };
        CertificateId::try_from(step.secrets_of::<CertificateRequest>()?.certificate()?).ok()
    }

    async fn advance(
        &self,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        OrderProgress { stage, not_before }: OrderProgress,
        request: Option<&OrderRequest>,
    ) -> Result<Next<OrderProgress, Certificate>, DeploymentError> {
        if let Some(until) = not_before.filter(|until| *until > Timestamp::now()) {
            return Ok(waiting(step, stage, Some(until), "it goes on once the pause its last answer asked for is over".to_owned()));
        }
        let material = step.secrets().and_then(CertificateRequest::secrets).cloned();
        let is_left = stage.order().is_some_and(|order| request.is_none_or(|request| request.names != order.request().names));
        match (stage, material) {
            (OrderStage::Withdrawing { proofs, outcome }, material) => self.withdraw(step, proofs, outcome, material, request).await,
            (stage, Some(KeyMaterial::Issued(_))) => Ok(proceeding(stage.ended(OrderOutcome::Issued))),
            (stage, _) if is_left => Ok(proceeding(stage.ended(request.map_or_else(|| OrderOutcome::Refused(UNDECLARED.to_owned()), |_| OrderOutcome::Renamed)))),
            (OrderStage::Proving { order, proofs }, _) => {
                let proving = |proofs| OrderStage::Proving { order: order.clone(), proofs };
                self.publish(step, proofs, proving, |proofs| OrderStage::Validating { order: order.clone(), proofs }).await
            }
            (OrderStage::Ordering(order), Some(KeyMaterial::Ordered(key))) => match self.obstacle(&order).await? {
                Some(Obstacle { needs_owner: true, reason }) => Ok(Next::Wait { stage: OrderStage::Ordering(order).into(), until: Until::Action, reason }),
                Some(Obstacle { needs_owner: false, reason }) => Ok(waiting(step, OrderStage::Ordering(order), None, reason)),
                None => self.ask(step, order, &key, Vec::new()).await,
            },
            (OrderStage::Validating { order, proofs }, Some(KeyMaterial::Ordered(key))) => self.ask(step, order, &key, proofs).await,
            (OrderStage::Ordering(_) | OrderStage::Validating { .. }, None) => Err(refused(&step.change.address, "records an order without its key")),
        }
    }

    async fn withdraw(
        &self,
        step: &Step<'_, Infrastructure, DeploymentError>,
        proofs: Vec<Proof>,
        outcome: OrderOutcome,
        material: Option<KeyMaterial>,
        request: Option<&OrderRequest>,
    ) -> Result<Next<OrderProgress, Certificate>, DeploymentError> {
        let standing = proofs.into_iter().filter(|proof| !proof.is_written()).collect_vec();
        if !standing.is_empty() {
            let withdrawing = |proofs| OrderStage::Withdrawing { proofs, outcome: outcome.clone() };
            return self.publish(step, standing, withdrawing, withdrawing).await;
        }
        match (outcome, material, request) {
            (OrderOutcome::Issued, Some(KeyMaterial::Issued(certificate)), _) => Ok(Next::Complete(certificate)),
            (OrderOutcome::Issued, ..) => Err(refused(&step.change.address, "records an issued certificate and holds none")),
            (OrderOutcome::Renamed, _, Some(request)) => Ok(proceeding(OrderStage::Ordering(request.clone().into()))),
            (OrderOutcome::Renamed, _, None) => Ok(Next::Undone { reason: UNDECLARED.to_owned() }),
            (OrderOutcome::Refused(reason), ..) => Ok(Next::Undone { reason }),
        }
    }

    // --- [AUTHORITY]

    async fn ask(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, order: Order, key: &PrivateKey, proofs: Vec<Proof>) -> Result<Next<OrderProgress, Certificate>, DeploymentError> {
        let account = self.account().await?;
        step.admit().await?;
        let answer = step.bounded(account.advance(&order, key, Duration::ZERO, async |_| Ok::<_, RequestError>(()))).await?;
        let current = if proofs.is_empty() { OrderStage::Ordering(order) } else { OrderStage::Validating { order, proofs } };
        match answer {
            Ok(acme::Progress::Next(order)) if order.proofs().is_empty() => Ok(proceeding(OrderStage::Ordering(order))),
            Ok(acme::Progress::Next(order)) => Ok(proceeding(OrderStage::Proving { proofs: self.proofs(&order).await?, order })),
            Ok(acme::Progress::Wait { until }) => Ok(waiting(step, current, until, "the authority is still working on it".to_owned())),
            Ok(acme::Progress::Issued(certificate)) => {
                step.keep_secrets(CertificateRequest::into_secrets(KeyMaterial::Issued(certificate))).await?;
                Ok(proceeding(current.ended(OrderOutcome::Issued)))
            }
            Ok(acme::Progress::Ended(reason)) => Ok(proceeding(current.ended(OrderOutcome::Refused(Report::new(reason).to_string())))),
            Err(refusal) if refusal.kind() == ErrorKind::ResourceBusy => {
                let until = refusal.retry_at().unwrap_or_else(|| Timestamp::now() + PAUSE);
                Ok(waiting(step, current, Some(until), Report::new(refusal).to_string()))
            }
            Err(error) => Err(error.into()),
        }
    }

    // --- [PROOFS]

    fn zones(&self) -> BTreeMap<String, &DnsZone> {
        let proven = self.environment.certificates(self.routes).into_iter().filter_map(|(hostname, issuance)| match issuance {
            Ok(Issuance::Dns(_, zone)) => Some((hostname.as_ref().parse::<Domain>().ok()?.validation_name(), zone)),
            Ok(Issuance::Http(_) | Issuance::Private) | Err(_) => None,
        });
        proven.collect()
    }

    async fn located(&self, domain: &Domain) -> Result<Result<(&DnsZone, Authority, ChallengeLocation), Obstacle>, DeploymentError> {
        let record = domain.validation_name();
        let declared = self.zones().remove(&record).ok_or_else(|| DeploymentError::reported(FailureClass::Refused, format!("no zone of the environment takes the proof for {domain}")))?;
        let state = self.claim.current().await?;
        let authority = Authority::open(self.operator.supplier_accounts().await?, &state, declared).await?;
        let own = &authority.zone.zone().observed;
        Ok(match ChallengeLocation::follow(&resolver()?, &record).await {
            Ok(location) if own.serves(&location.zone.to_string()) => Ok((declared, authority, location)),
            Ok(ChallengeLocation { name, .. }) => Err(Obstacle {
                needs_owner: true,
                reason: format!("the proof for {domain} would stand at {name}, outside {}. The owner of {domain} has to add {}", own.domain, Alias::proof(domain, declared)),
            }),
            Err(error) => Err(Obstacle { needs_owner: false, reason: format!("nobody can read yet where the proof for {domain} stands: {}", Report::new(error)) }),
        })
    }

    async fn obstacle(&self, order: &Order) -> Result<Option<Obstacle>, DeploymentError> {
        let Order::Requested(request) = order else { return Ok(None) };
        let located = join_all(request.names.iter().map(async |domain| Ok::<_, DeploymentError>(self.located(domain).await?.err()))).await;
        let joined = |all: Obstacle, next: Obstacle| Obstacle { needs_owner: all.needs_owner || next.needs_owner, reason: format!("{}\n{}", all.reason, next.reason) };
        Ok(DeploymentError::collected(located)?.into_iter().flatten().reduce(joined))
    }

    async fn proofs(&self, order: &Order) -> Result<Vec<Proof>, DeploymentError> {
        let owner = ownership::owner(&self.operator.project);
        let publishing = order.proofs().iter().map(async |(domain, values)| {
            let refused = |Obstacle { needs_owner, reason }| DeploymentError::reported(if needs_owner { FailureClass::Refused } else { FailureClass::Unavailable }, reason);
            let (declared, authority, location) = self.located(domain).await?.map_err(refused)?;
            Ok::<_, DeploymentError>(Proof { declared: declared.clone(), publication: authority.zone.challenge(owner, &location, values)?, mirror: None })
        });
        DeploymentError::collected(join_all(publishing).await)
    }

    async fn publish(
        &self,
        step: &Step<'_, Infrastructure, DeploymentError>,
        proofs: Vec<Proof>,
        current: impl FnOnce(Vec<Proof>) -> OrderStage,
        served: impl FnOnce(Vec<Proof>) -> OrderStage,
    ) -> Result<Next<OrderProgress, Certificate>, DeploymentError> {
        step.admit().await?;
        let (accounts, state) = (self.operator.supplier_accounts().await?, self.claim.current().await?);
        let advancing = proofs.into_iter().map(async |Proof { declared, publication, mirror }| {
            let ((publication, mirror), turn) = Authority::open(accounts, &state, &declared).await?.advance((publication, mirror)).await?;
            Ok::<_, DeploymentError>((Proof { declared, publication, mirror }, turn))
        });
        let advanced = DeploymentError::collected(step.bounded(join_all(advancing)).await?)?;
        let (proofs, turns): (Vec<_>, Vec<_>) = advanced.into_iter().unzip();
        let is_moving = turns.iter().any(|turn| matches!(turn, Turn::Stage));
        let waits = turns.iter().filter_map(|turn| if let Turn::Wait { after, reason } = turn { Some((*after, Report::new(reason).to_string())) } else { None });
        let wait = waits.min();
        Ok(match wait {
            _ if is_moving => proceeding(current(proofs)),
            Some((after, reason)) => waiting(step, current(proofs), after.and_then(|after| Timestamp::now().checked_add(after).ok()), reason),
            None => proceeding(served(proofs)),
        })
    }
}

// --- [TRANSITIONS]

fn proceeding(stage: OrderStage) -> Next<OrderProgress, Certificate> { Next::Stage(stage.into()) }

fn waiting(step: &Step<'_, Infrastructure, DeploymentError>, stage: OrderStage, until: Option<Timestamp>, reason: String) -> Next<OrderProgress, Certificate> {
    let now = Timestamp::now();
    let left = until.map_or(INTERVAL, |until| until.duration_since(now).max(INTERVAL));
    let since = step.request.waiting.as_ref().map_or(now, |waiting| waiting.since);
    let is_near = now.duration_since(since) + left <= PATIENCE;
    Next::Wait { stage: OrderProgress { stage, not_before: until }, until: if is_near { Until::After(left.unsigned_abs()) } else { Until::NextRun }, reason }
}

fn undone(OrderProgress { stage, .. }: OrderProgress, cause: Cause<'_, DeploymentError>) -> Undo<OrderProgress> {
    let reason = match cause {
        Cause::Failed(error) if !matches!(error.class(), FailureClass::Refused | FailureClass::Defect) => return Undo::Irreversible,
        Cause::Failed(error) => Report::new(error).to_string(),
        Cause::Withdrawn(withdrawal) => withdrawal.to_string(),
    };
    match stage {
        OrderStage::Ordering(_) => Undo::Nothing,
        stage @ OrderStage::Withdrawing { .. } => Undo::Stage(stage.into()),
        stage @ (OrderStage::Proving { .. } | OrderStage::Validating { .. }) => Undo::Stage(stage.ended(OrderOutcome::Refused(reason)).into()),
    }
}
