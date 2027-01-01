use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;

use futures::future::join_all;
use futures::stream::{self, StreamExt};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use zirbana::names::Hostname;
use zirbana::reference::{Address, Id, Kind};
use zirbana_accounts::http;
use zirbana_certificates::Certificate;
use zirbana_certificates::acme::{self, Account};
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::errors::StepError;
use zirbana_provisioning::graph::{Action, Change, Reason};
use zirbana_provisioning::record::{Request, Waiting};
use zirbana_state::Scope;

use super::EndEntity;
use super::accounts::account_address;
use crate::changes::execution::Executor;
use crate::errors::refused;
use crate::network::ingress::running_proxy;
use crate::notes::RenewalWindow;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::work::certificates::{CertificateRequest, OrderProgress};
use crate::state::work::steps::StepKind;
use crate::{DeploymentError, FailureClass};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SCHEDULE]

impl Snapshot {
    pub(crate) fn renews_at(&self, address: &Address, certificate: &Certificate) -> Timestamp { self.schedule(address, certificate).map_or_else(|| certificate.renew_at(), |schedule| schedule.at) }

    fn schedule(&self, address: &Address, certificate: &Certificate) -> Option<&acme::Renewal> { self.renewals.get(address).filter(|schedule| schedule.fingerprint == certificate.fingerprint()) }
}

impl Operator<'_> {
    pub(crate) fn renewal_windows(&self, state: &Snapshot) -> BTreeMap<Hostname, RenewalWindow> {
        let ordered = self.ordered_certificates(state).filter_map(|(address, certificate)| {
            let Some(StepKind::Certificate(subject)) = StepKind::of(&address) else { return None };
            Some((subject.clone(), RenewalWindow { from: state.renews_at(&address, certificate), until: *certificate.validity.end() }))
        });
        ordered.collect()
    }

    fn ordered_certificates<'state>(&self, state: &'state Snapshot) -> impl Iterator<Item = (Address, &'state Certificate)> + use<'state> {
        let ordered = self.route_certificates().into_iter().filter(|(_, entity)| entity.issuer.is_public());
        ordered.filter_map(|(address, _)| state.certificate(&address.parent()?).map(|certificate| (address, certificate)))
    }

    async fn schedule_renewals(&self) -> Result<(), DeploymentError> {
        let (state, now) = (self.state().await?, Timestamp::now());
        let is_due = |(address, certificate): &(Address, &Certificate)| state.schedule(address, certificate).is_none_or(|schedule| schedule.ask_again <= now);
        let unscheduled = self.ordered_certificates(&state).filter(is_due).collect_vec();
        let Some((_, credentials)) = state.authority_account().filter(|_| !unscheduled.is_empty()) else { return Ok(()) };
        let asking = self.run.bounded(async || {
            let account = Account::open(http::client()?, credentials).await;
            let account = account.inspect_err(|error| tracing::warn!(error = %Report::new(error), "the authority does not say when its certificates renew"));
            let asked = unscheduled.iter().map(async |(address, certificate)| {
                let former = state.schedule(address, certificate);
                let renewal = match &account {
                    Ok(account) => account.renewal(certificate, former).await,
                    Err(reason) => acme::Renewal::unanswered(certificate, former, reason),
                };
                (address.clone(), renewal)
            });
            Ok::<_, DeploymentError>(join_all(asked).await)
        });
        let schedules = asking.await?;
        let scope = Scope::write(schedules.iter().map(|(address, _)| address.operation()));
        let recording = self.claimed(scope, "record when certificates renew", async |claimed| Ok(claimed.claim.update(|state| state.renewals.extend(schedules)).await?));
        recording.await
    }
}

// --- [RENEWAL]

impl Snapshot {
    fn renewal(&self, address: &Address, entity: &EndEntity, now: Timestamp) -> Option<Result<(), DeploymentError>> {
        const PAUSES: i32 = 180;
        let is_paused = entity.issuer.is_public() && self.is_changing_account_key();
        let record = self.record(address).filter(|record| record.current.is_some() && !is_paused)?;
        let validity = &self.certificate(&address.parent()?)?.validity;
        if let Some(open) = record.open() {
            let paused = open.receipt_of::<CertificateRequest>().and_then(|OrderProgress { not_before, .. }| *not_before);
            return (open.action != Action::Remove && paused.is_none_or(|until| until <= now)).then_some(Ok(()));
        }
        if !self.permits(entity, now) || self.observe_certificate(address, entity, now) == ObservedState::Current {
            return None;
        }
        let pause = validity.end().duration_since(*validity.start()) / PAUSES;
        let refusal = record.latest.as_ref().and_then(|request| Some((request.ended()? + pause, request.rejection()?))).filter(|(until, _)| now < *until);
        Some(refusal.map_or(Ok(()), |(until, reason)| Err(refused(address, format!("could not be renewed, and is asked for again at {until}: {reason}")))))
    }
}

impl Operator<'_> {
    pub(crate) async fn renew_certificates(&self) -> Result<(), DeploymentError> {
        let (state, now) = (self.state().await?, Timestamp::now());
        if state.is_stopped() {
            return Ok(());
        }
        let renewals = self.route_certificates().into_iter().filter_map(|(address, entity)| Some((state.renewal(&address, &entity, now)?, address, entity)));
        let renewing = stream::iter(renewals.collect_vec()).map(async |(renewal, address, entity)| {
            renewal?;
            let requires_action = state.open(&address).and_then(Request::waiting).as_ref().is_some_and(Waiting::requires_action);
            Box::pin(self.renew_certificate(&address, &entity)).await.map_err(|error| match error.awaited() {
                Some(_) if requires_action => refused(&address, format!("cannot be renewed before somebody acts: {error}")),
                Some(_) | None => error.at(address),
            })
        });
        let renewed = renewing.buffer_unordered(self.run.parallel.get()).collect::<Vec<Result<(), DeploymentError>>>().await;
        let installed = Box::pin(self.install_renewed()).await;
        let scheduled = Box::pin(self.schedule_renewals()).await;
        DeploymentError::all(renewed.into_iter().chain([installed, scheduled]).filter_map(Result::err).filter(|error| !error.is_postponed()))
    }

    async fn renew_certificate(&self, address: &Address, entity: &EndEntity) -> Result<(), DeploymentError> {
        let scope = Scope::write([address]).reading([account_address()]);
        let ordering = self.claimed(scope, format!("renew {address}"), async |claimed| {
            let state = claimed.state();
            let Some(record) = state.record(address) else { return Ok(()) };
            let change = record.open().map_or_else(
                || Change { address: address.clone(), action: Action::Update, reason: Reason::Requested, work: CertificateRequest { issuer: entity.issuer.clone() }.into(), basis: record.basis(), .. },
                |open| open.resumed(address.clone()),
            );
            let enrollment = claimed.enrollment();
            Executor { claimed: claimed.context(), patience: Some(Duration::ZERO), .. }.perform(change, async |step| enrollment.issue(Some(entity.clone()), step).await).await.map(drop)
        });
        ordering.await
    }
}

// --- [INSTALLATION]

impl Operator<'_> {
    async fn install_renewed(&self) -> Result<(), DeploymentError> {
        const CATCHES_UP_WITHIN: SignedDuration = SignedDuration::from_hours(24);
        let (state, since) = (self.state().await?, Timestamp::now() - CATCHES_UP_WITHIN);
        let mut issued = state.records.values().filter_map(|record| record.current.as_ref()).filter(|request| request.work_of::<CertificateRequest>().is_some());
        if !issued.any(|request| request.ended().is_some_and(|ended| since <= ended)) {
            return Ok(());
        }
        let installing = stream::iter(state.serving_machines().collect_vec()).map(async |machine| Box::pin(self.install_renewed_at(&machine, &state)).await.map_err(|error| error.at(&machine)));
        let installed = installing.buffer_unordered(self.run.parallel.get()).collect::<Vec<_>>().await;
        let is_absent = |error: &DeploymentError| error.class() == FailureClass::Unavailable;
        let is_served = installed.iter().any(|installed| !installed.as_ref().is_err_and(is_absent));
        let (absent, failed): (Vec<_>, Vec<_>) = installed.into_iter().filter_map(Result::err).partition(|error| is_served && is_absent(error));
        for error in absent {
            tracing::warn!(%error, "an entrance gets the renewed certificates once it answers again");
        }
        DeploymentError::all(failed)
    }

    async fn install_renewed_at(&self, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<(), DeploymentError> {
        let asking = self.run.bounded(async || {
            let declared = self.declared_machine(machine, state).ok_or_else(|| DeploymentError::unplanned(machine.name()))?;
            let docker = self.docker(declared, state).await?;
            let Some(proxy) = running_proxy(&docker, &self.entrance()).await? else { return Ok(true) };
            Ok::<_, DeploymentError>(self.certificate_files(Some(state)).is_installed(&proxy).await?)
        });
        if asking.await? {
            return Ok(());
        }
        self.attended(machine, async |entrances| entrances.refresh_certificates(machine).await).await
    }
}
