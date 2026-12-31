use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use futures::stream::{self, StreamExt};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::names::Hostname;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::Addressed;
use zirbana_accounts::http;
use zirbana_certificates::Certificate;
use zirbana_certificates::acme::Account;
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::errors::{Pending, StepError};
use zirbana_provisioning::graph::{Action, Change, Reason};
use zirbana_provisioning::record::{Outcome, Waiting};
use zirbana_state::{Scope, StateFailure};

use super::EndEntity;
use super::accounts::account_address;
use crate::changes::execution::Executor;
use crate::errors::refused;
use crate::network::ingress::{Entrances, running_proxy};
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::work::certificates::{CertificateRequest, OrderProgress, RenewalSchedule};
use crate::state::work::steps::StepKind;
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const PAUSES: i32 = 180;

const ASKS_AFTER: SignedDuration = SignedDuration::from_hours(1);

const CATCHES_UP_WITHIN: SignedDuration = SignedDuration::from_hours(24);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[display("from {from} until {until}")]
pub struct RenewalWindow {
    #[schemars(with = "String")]
    pub from: Timestamp,
    #[schemars(with = "String")]
    pub until: Timestamp,
}

enum Renewal {
    Due { requires_action: bool },
    Refused { reason: String, until: Timestamp },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SCHEDULE]

impl Snapshot {
    pub(crate) fn renews_at(&self, address: &Address, certificate: &Certificate) -> Timestamp { self.schedule(address, certificate).map_or_else(|| certificate.renew_at(), |schedule| schedule.at) }

    fn schedule(&self, address: &Address, certificate: &Certificate) -> Option<&RenewalSchedule> { self.renewals.get(address).filter(|schedule| schedule.fingerprint == certificate.fingerprint()) }

    fn renewal(&self, address: &Address, entity: &EndEntity, now: Timestamp) -> Option<Renewal> {
        let is_paused = entity.issuer.is_public() && self.is_changing_account_key();
        let record = self.record(address).filter(|record| record.current.is_some() && !is_paused)?;
        let validity = &self.certificate(&address.parent()?)?.validity;
        let pause = validity.end().duration_since(*validity.start()) / PAUSES;
        let latest = record.latest.as_ref();
        if let Some(open) = record.open() {
            let paused = open.receipt_of::<CertificateRequest>().and_then(|OrderProgress { not_before, .. }| *not_before);
            let requires_action = open.waiting().as_ref().is_some_and(Waiting::requires_action);
            return (open.action != Action::Remove && paused.is_none_or(|until| until <= now)).then_some(Renewal::Due { requires_action });
        }
        if !self.permits(entity, now) || self.observe_certificate(address, entity, now) == ObservedState::Current {
            return None;
        }
        let refused = latest.and_then(|request| match &request.outcome {
            Some(Outcome { at, result: Err(reason) }) => Some((*at + pause, reason)),
            Some(Outcome { result: Ok(_), .. }) | None => None,
        });
        Some(match refused.filter(|(until, _)| now < *until) {
            Some((until, reason)) => Renewal::Refused { reason: reason.clone(), until },
            None => Renewal::Due { requires_action: false },
        })
    }

    fn has_issued_since(&self, since: Timestamp) -> bool {
        let mut issued = self.records.values().filter_map(|record| record.current.as_ref()).filter(|request| request.work_of::<CertificateRequest>().is_some());
        issued.any(|request| request.outcome.as_ref().is_some_and(|outcome| since <= outcome.at))
    }
}

impl Operator<'_> {
    fn ordered_certificates<'state>(&self, state: &'state Snapshot, routes: &[Addressed]) -> impl Iterator<Item = (Address, &'state Certificate)> + use<'state> {
        let ordered = self.route_certificates(routes).into_iter().filter(|(_, entity)| entity.issuer.is_public());
        ordered.filter_map(|(address, _)| state.certificate(&address.parent()?).map(|certificate| (address, certificate)))
    }

    pub(crate) fn renewal_windows(&self, state: &Snapshot, routes: &[Addressed]) -> BTreeMap<Hostname, RenewalWindow> {
        let ordered = self.ordered_certificates(state, routes).filter_map(|(address, certificate)| {
            let Some(StepKind::Certificate(subject)) = StepKind::of(&address) else { return None };
            Some((subject.clone(), RenewalWindow { from: state.renews_at(&address, certificate), until: *certificate.validity.end() }))
        });
        ordered.collect()
    }

    async fn schedule_renewals(&self, routes: &[Addressed]) -> Result<(), DeploymentError> {
        let (state, now) = (self.state().await?, Timestamp::now());
        let is_due = |(address, certificate): &(Address, &Certificate)| state.schedule(address, certificate).is_none_or(|schedule| schedule.ask_again <= now);
        let unscheduled = self.ordered_certificates(&state, routes).filter(is_due).collect_vec();
        let Some((_, credentials)) = state.authority_account().filter(|_| !unscheduled.is_empty()) else { return Ok(()) };
        let asking = self.run.bounded(async || {
            let account = Account::open(http::client()?, credentials).await;
            let account = account.inspect_err(|error| tracing::warn!(error = %Report::new(error), "the authority does not say when its certificates renew")).ok();
            let asked = unscheduled.iter().map(async |(address, certificate)| {
                let suggested = OptionFuture::from(account.as_ref().map(|account| account.renewal(certificate))).await;
                let (at, ask_again) = suggested.map_or_else(|| (certificate.renew_at(), now + ASKS_AFTER), |renewal| (renewal.at, renewal.ask_again));
                (address.clone(), RenewalSchedule { fingerprint: certificate.fingerprint(), at, ask_again })
            });
            Ok::<_, DeploymentError>(join_all(asked).await)
        });
        let schedules = asking.await?;
        let scope = Scope::write(schedules.iter().map(|(address, _)| address.operation()));
        let recording = self.claimed(scope, "record when certificates renew", async |claimed| {
            let recording = claimed.claim.update(|state| {
                state.renewals.extend(schedules);
                Ok::<_, StateFailure>(())
            });
            Ok(recording.await?)
        });
        recording.await
    }

    // --- [RENEWAL]

    pub(crate) async fn renew_certificates(&self) -> Result<(), DeploymentError> {
        let (state, now) = (self.state().await?, Timestamp::now());
        if state.is_stopped() {
            return Ok(());
        }
        let routes = self.addressed_routes().0.into_iter().map(|(_, routed)| routed).collect_vec();
        let renewals = self.route_certificates(&routes).into_iter().filter_map(|(address, entity)| Some((state.renewal(&address, &entity, now)?, address, entity)));
        let renewing = stream::iter(renewals.collect_vec()).map(async |(renewal, address, entity)| match renewal {
            Renewal::Refused { reason, until } => Some(refused(&address, format!("could not be renewed, and is asked for again at {until}: {reason}"))),
            Renewal::Due { requires_action } => match Box::pin(self.renew_certificate(&routes, &address, &entity)).await {
                Err(error) if requires_action && matches!(error.pending(), Some(Pending::Awaiting(_))) =>
                    Some(refused(&address, format!("cannot be renewed before somebody acts: {}", Report::new(error)))),
                renewed => settled(renewed).map_err(|error| error.at(address)).err(),
            },
        });
        let failed = renewing.buffer_unordered(self.run.parallel.get()).collect::<Vec<_>>().await;
        let installed = Box::pin(self.install_renewed(&routes)).await;
        let scheduled = settled(Box::pin(self.schedule_renewals(&routes)).await);
        DeploymentError::all(failed.into_iter().flatten().chain([installed.err(), scheduled.err()].into_iter().flatten()))
    }

    async fn renew_certificate(&self, routes: &[Addressed], address: &Address, entity: &EndEntity) -> Result<(), DeploymentError> {
        let scope = Scope::write([address]).reading([account_address()]);
        let ordering = self.claimed(scope, format!("renew {address}"), async |claimed| {
            let state = claimed.state();
            let Some(record) = state.record(address) else { return Ok(()) };
            let change = record.open().map_or_else(
                || Change { address: address.clone(), action: Action::Update, reason: Reason::Requested, work: CertificateRequest { issuer: entity.issuer.clone() }.into(), basis: record.basis(), .. },
                |open| open.resumed(address.clone()),
            );
            let enrollment = claimed.enrollment(routes);
            Executor { claimed: claimed.context(), patience: Some(Duration::ZERO), .. }.perform(change, async |step| enrollment.issue(Some(entity.clone()), step).await).await.map(drop)
        });
        ordering.await
    }

    // --- [INSTALLATION]

    async fn install_renewed(&self, routes: &[Addressed]) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        if !state.has_issued_since(Timestamp::now() - CATCHES_UP_WITHIN) {
            return Ok(());
        }
        let installing = stream::iter(state.serving().map(|(machine, _)| machine).collect_vec()).map(async |machine| {
            let installed = settled(Box::pin(self.install_renewed_at(&machine, routes, &state)).await);
            (machine, installed)
        });
        let installed = installing.buffer_unordered(self.run.parallel.get()).collect::<Vec<_>>().await;
        let is_served = installed.iter().any(|(_, installed)| installed.is_ok());
        let failed = installed.into_iter().filter_map(|(machine, installed)| Some((machine, installed.err()?)));
        let (absent, failed): (Vec<_>, Vec<_>) = failed.partition(|(_, error)| is_served && matches!(error.class(), FailureClass::Unavailable));
        for (machine, error) in absent {
            tracing::warn!(%machine, error = %Report::new(error), "its entrance gets the renewed certificates once it answers again");
        }
        DeploymentError::all(failed.into_iter().map(|(machine, error)| error.at(&machine)))
    }

    async fn install_renewed_at(&self, machine: &Id<{ Kind::Machine }>, routes: &[Addressed], state: &Snapshot) -> Result<(), DeploymentError> {
        let asking = self.run.bounded(async || {
            let declared = self.declared_machine(machine, state).ok_or_else(|| DeploymentError::Unplanned { name: machine.name().clone() })?;
            let docker = self.docker(declared, state).await?;
            let Some(proxy) = running_proxy(&docker).await? else { return Ok(true) };
            Ok::<_, DeploymentError>(self.certificate_files(routes, Some(state)).is_installed(&proxy).await?)
        });
        if asking.await? {
            return Ok(());
        }
        let address = Address::from(machine).child(Segment::Ingress).operation();
        let installing =
            self.claimed(Scope::write([&address]), format!("renew the certificates at the entrance of {machine}"), async |claimed| Entrances::new(claimed).refresh_certificates(machine).await);
        installing.await
    }
}

fn settled(turn: Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    match turn {
        Err(DeploymentError::Store(StateFailure::Held { .. })) => Ok(()),
        Err(error) if matches!(error.pending(), Some(Pending::Awaiting(_) | Pending::Stopped)) => Ok(()),
        turn => turn,
    }
}
