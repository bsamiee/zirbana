use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use secrecy::{ExposeSecret, SecretString};
use zirbana::names::{Hostname, Name};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::Issuance;
use zirbana_certificates::{Certificate, Domain, SubjectName};
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::graph::Interruption;
use zirbana_provisioning::outputs::Secret;
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::{CertificateChanges, CertificateName, LoadedConfiguration, Proxy, RouteError};

use super::publications::at_each;
use super::{Entrances, LOADS_WITHIN, is_own};
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::work::routes::{Carrier, Entrance};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct CertificateFiles<'state> {
    preview: Option<&'state Name>,
    issued: BTreeSet<SubjectName>,
    recorded: BTreeMap<String, Option<&'state Certificate>>,
}

impl CertificateFiles<'_> {
    pub(crate) async fn is_installed(&self, proxy: &Proxy<Container>) -> Result<bool, RouteError> { Ok(self.changes(&proxy.loaded().await?, false, Interruption::None).files.is_empty()) }

    pub(super) const fn is_empty(&self) -> bool { self.recorded.is_empty() }

    pub(super) async fn compare(&self, proxy: &Proxy<Container>) -> Result<(ObservedState, Interruption), RouteError> {
        let loaded = proxy.loaded().await?;
        let interruption = if loaded.ordered_names().iter().any(|name| self.issues(name)) { Interruption::Service } else { Interruption::None };
        let CertificateChanges { files, forgotten, .. } = self.changes(&loaded, true, interruption);
        let changed = files.into_keys().filter_map(|name| if let CertificateName::Named(file) = name { Some(file.replace('_', "*")) } else { None });
        let changed = changed.chain(forgotten.iter().map(ToString::to_string)).map(|name| format!("certificate of {name}")).collect::<BTreeSet<_>>();
        Ok((changed.into(), interruption))
    }

    fn changes<'files>(&'files self, loaded: &'files LoadedConfiguration, removes: bool, permitted: Interruption) -> CertificateChanges<'files> {
        let desired = self.recorded.iter().filter_map(|(file, certificate)| Some((CertificateName::Named(file), (*certificate)?)));
        let is_leaving = |name: CertificateName<'_>| matches!(name, CertificateName::Named(file) if removes && is_own(self.preview, file) && !self.recorded.contains_key(file));
        let is_answered = |name: &SubjectName| self.recorded.values().flatten().any(|certificate| certificate.answers_for(name));
        loaded.certificate_changes(desired, is_leaving, |name| permitted == Interruption::Service && self.issues(name) && is_answered(name))
    }

    fn issues(&self, name: &SubjectName) -> bool { self.issued.iter().any(|own| own.covers(name)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) fn certificate_files<'state>(&'state self, state: Option<&'state Snapshot>) -> CertificateFiles<'state> {
        let issued = self.issuances().filter(|(_, issuance)| !matches!(issuance, Issuance::Http(_))).filter_map(|(hostname, _)| hostname.as_ref().parse().ok());
        let serving = state.into_iter().flat_map(|state| self.issuances().filter_map(move |(hostname, _)| Some(state.certified(hostname)?.0))).collect::<BTreeSet<_>>();
        let recorded = state.into_iter().flat_map(Snapshot::issued).map(|(subject, certificate)| (file(self.preview(), subject), serving.contains(subject).then_some(certificate)));
        CertificateFiles { preview: self.preview(), issued: issued.collect(), recorded: recorded.collect() }
    }
}

impl Entrances<'_> {
    pub(crate) async fn refresh_certificates(&self, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let (state, carrier) = (self.state(), Carrier::Entrance(machine.clone()));
        let Some(proxy) = self.proxy(&carrier, &state).await? else { return Ok(()) };
        Ok(self.install_certificates(&carrier, &proxy, Some(&proxy.loaded().await?), Interruption::None).await?)
    }

    pub(crate) async fn withdraw_certificate(&self, subject: &Hostname) -> Result<(), DeploymentError> {
        const ORDERS_WITHIN: Duration = Duration::from_mins(3);
        let serving = self.claim.current().await?.serving_machines().map(|machine| Address::from(&machine)).collect::<BTreeSet<_>>();
        let withdrawing = self.holding(serving, async |entrances| {
            let state = entrances.state();
            let declared = entrances.routed().map(|routed| &routed.hostname).collect::<BTreeSet<_>>();
            let left = state.led().filter(|host| !declared.contains(host) && state.issued_for(host).any(|(issued, _)| issued == subject)).collect::<BTreeSet<_>>();
            left.is_empty().ok_or_else(|| {
                let address = Address::from(Segment::Route(subject.clone())).child(Segment::Certificate);
                DeploymentError::waiting(format_args!("a former version still answers at {}", left.iter().format(", "))).at(address)
            })?;
            let file = file(entrances.preview(), subject);
            let ordered = entrances.issuances().filter(|(hostname, issuance)| matches!(issuance, Issuance::Http(_)) && state.name(hostname).is_some());
            let covered = ordered.filter(|(hostname, _)| state.issued_for(hostname).any(|(issued, _)| issued == subject));
            let successors = covered.filter_map(|(hostname, _)| hostname.as_ref().parse::<Domain>().ok()).collect::<BTreeSet<_>>();
            let replacing = entrances.in_service(iter::empty(), async |state| {
                let group = entrances.group(state.serving_machines().filter(|machine| entrances.is_entrance(machine)).map(Carrier::Entrance).collect(), state).await?;
                let replacing = at_each(&group, async |carrier, proxy| {
                    entrances.order(carrier, proxy, &successors, ORDERS_WITHIN).await?;
                    let loaded = proxy.loaded().await?;
                    proxy.install_certificates(&loaded.certificate_changes([], |name| name == CertificateName::Named(&file), |_| false), LOADS_WITHIN).await
                });
                replacing.await
            });
            Ok(replacing.await?)
        });
        withdrawing.await
    }

    pub(super) async fn install_certificates(&self, carrier: &Carrier, proxy: &Proxy<Container>, loaded: Option<&LoadedConfiguration>, permitted: Interruption) -> Result<(), RouteError> {
        let (Carrier::Entrance(machine), Some(loaded)) = (carrier, loaded) else { return Ok(()) };
        let state = self.state();
        proxy.install_certificates(&self.certificate_files(Some(&state)).changes(loaded, self.is_entrance(machine), permitted), LOADS_WITHIN).await
    }

    pub(super) async fn order(&self, carrier: &Carrier, proxy: &Proxy<Container>, domains: &BTreeSet<Domain>, within: Duration) -> Result<(), RouteError> {
        let ordered = join_all(domains.iter().map(async |domain| proxy.certify(domain, within).await.map(drop))).await.into_iter().collect();
        self.keep_ordered(carrier, proxy).await;
        ordered
    }

    pub(super) async fn keep_ordered(&self, carrier: &Carrier, proxy: &Proxy<Container>) {
        let keeping = async {
            let Some(held) = OptionFuture::from(self.preview().is_none().then(|| proxy.account())).await.transpose()?.flatten() else { return Ok(()) };
            let storage = str::from_utf8(held.expose_secret()).map_err(|error| DeploymentError::reported(FailureClass::Defect, error))?;
            let ordered = Some(Secret::from(SecretString::from(storage)));
            if self.state().entrance(carrier.machine()).is_none_or(|entrance| entrance.ordered == ordered) {
                return Ok(());
            }
            let recording = async |claimed: &Claimed<'_>| Ok(claimed.claim.record_entrance(carrier.machine(), |known| Some(Entrance { ordered, ..known? })).await?);
            self.beside([Address::from(carrier).operation()], recording).await
        };
        let kept: Result<(), DeploymentError> = keeping.await;
        kept.unwrap_or_else(|error| tracing::warn!(%carrier, %error, "the certificates that its proxy ordered are not kept for a server that takes its place"));
    }
}

fn file(preview: Option<&Name>, subject: &Hostname) -> String { iter::chain(preview.map(ToString::to_string), [subject.as_ref().replace('*', "_")]).join(".") }
