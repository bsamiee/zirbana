use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretString};
use zirbana::names::Hostname;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::Issuance;
use zirbana_certificates::{Certificate, Domain, SubjectName};
use zirbana_docker::Project;
use zirbana_provisioning::errors::{ChangeError, Fault, Pending};
use zirbana_provisioning::outputs::Secret;
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::{CertificateName, Certificates, Proxy, RouteError};
use zirbana_state::StateFailure;

use super::publications::{PublishError, at_each};
use super::{Entrances, LOADS_WITHIN, is_own, preview, running_proxy};
use crate::network::certificates::issuances;
use crate::state::work::routes::Carrier;
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const ORDERS_WITHIN: Duration = Duration::from_mins(3);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(super) struct Comparison {
    pub changed: BTreeSet<String>,
    pub is_stopping: bool,
}

#[derive(Debug)]
pub(crate) struct CertificateFiles<'state> {
    preview: Option<&'state str>,
    issued: BTreeSet<SubjectName>,
    recorded: BTreeSet<String>,
    installed: BTreeMap<String, &'state Certificate>,
    returning: BTreeMap<String, &'state Certificate>,
}

impl<'state> CertificateFiles<'state> {
    pub(crate) fn new(project: &'state Project, issuances: BTreeMap<&Hostname, Issuance<'_>>, state: Option<&'state Snapshot>) -> Self {
        let preview = preview(project);
        let (resolved, certified): (Vec<_>, Vec<_>) = issuances.into_iter().partition_map(|(hostname, issuance)| match issuance {
            Issuance::Http(_) => Either::Left(hostname),
            Issuance::Dns(..) | Issuance::Private => Either::Right(hostname),
        });
        let [resolved, issued] = [&resolved, &certified].map(|hostnames| hostnames.iter().filter_map(|hostname| hostname.as_ref().parse::<SubjectName>().ok()).collect::<BTreeSet<_>>());
        let filed = |(subject, certificate): (&Hostname, &'state Certificate)| (file(preview, subject), certificate);
        let installed = state.into_iter().flat_map(|state| certified.iter().filter_map(move |hostname| state.certified(hostname))).map(filed).collect::<BTreeMap<_, _>>();
        let recorded = state.into_iter().flat_map(Snapshot::issued).map(filed).collect::<BTreeMap<_, _>>();
        let is_resolved = |name: &SubjectName| resolved.contains(name) && !installed.values().any(|certificate| certificate.answers_for(name));
        let returning = recorded.iter().filter(|(file, certificate)| !installed.contains_key(*file) && certificate.names.iter().all(is_resolved));
        let returning = returning.map(|(file, certificate)| (file.clone(), *certificate)).collect();
        Self { preview, issued, recorded: recorded.into_keys().collect(), installed, returning }
    }

    pub(super) const fn is_empty(&self) -> bool { self.recorded.is_empty() }

    fn changes<'files>(&'files self, held: &'files Certificates) -> BTreeMap<CertificateName<'files>, Option<&'files Certificate>> {
        held.changes(named(&self.installed), |name| match name {
            CertificateName::Named(file) => is_own(self.preview, file) && (self.returning.contains_key(file) || !self.recorded.contains(file)),
            CertificateName::Default => false,
        })
    }

    fn is_returning(&self, name: CertificateName<'_>) -> bool { matches!(name, CertificateName::Named(file) if self.returning.contains_key(file)) }

    pub(super) async fn compare(&self, proxy: &Proxy<Container<'_>>) -> Result<Comparison, RouteError> {
        let held = proxy.certificates().await?;
        let (changes, ordered) = (self.changes(&held), held.ordered().collect::<BTreeSet<_>>());
        let superseded = ordered.iter().filter(|name| self.installed.values().any(|certificate| certificate.answers_for(name))).map(ToString::to_string);
        let changed = changes.keys().filter_map(|name| if let CertificateName::Named(file) = name { Some(file.replace('_', "*")) } else { None });
        let is_stopping = changes.keys().any(|name| self.is_returning(*name)) || ordered.iter().any(|name| self.issued.iter().any(|own| own.covers(name)));
        Ok(Comparison { changed: changed.chain(superseded).collect(), is_stopping })
    }

    fn due<'files>(&'files self, held: &'files Certificates, removes: bool) -> Vec<(CertificateName<'files>, Option<&'files Certificate>)> {
        let ordered = held.ordered().collect::<BTreeSet<_>>();
        let is_shadowed = |certificate: &Certificate| ordered.iter().any(|name| certificate.answers_for(name));
        self.changes(held).into_iter().filter(|(name, certificate)| !(self.is_returning(*name) || certificate.map_or(!removes, is_shadowed))).collect()
    }

    pub(crate) async fn is_installed(&self, proxy: &Proxy<Container<'_>>) -> Result<bool, RouteError> { Ok(self.due(&proxy.certificates().await?, false).is_empty()) }

    pub(super) async fn install(&self, proxy: &Proxy<Container<'_>>, removes: bool) -> Result<(), RouteError> {
        let held = proxy.certificates().await?;
        proxy.install_certificates(self.due(&held, removes), LOADS_WITHIN).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn file(preview: Option<&str>, subject: &Hostname) -> String { iter::chain(preview.map(str::to_owned), [subject.as_ref().replace('*', "_")]).join(".") }

fn named<'files>(files: &'files BTreeMap<String, &'files Certificate>) -> Vec<(CertificateName<'files>, &'files Certificate)> {
    files.iter().map(|(file, certificate)| (file.as_str().into(), *certificate)).collect()
}

impl Entrances<'_> {
    fn certificate_files<'state>(&'state self, state: &'state Snapshot) -> CertificateFiles<'state> {
        CertificateFiles::new(self.connections.project, issuances(self.connections.environment, self.routed()), Some(state))
    }

    pub(super) async fn install_certificates(&self, carrier: &Carrier, proxy: &Proxy<Container<'_>>, state: &Snapshot) -> Result<(), RouteError> {
        let files = self.certificate_files(state);
        let is_certified = !files.is_empty() || self.public_ingress().is_some_and(|public| public.certificates.is_some());
        let is_staying = matches!(carrier, Carrier::Entrance(machine) if self.is_declared(machine));
        if is_certified { files.install(proxy, is_staying).await } else { Ok(()) }
    }

    pub(crate) async fn refresh_certificates(&self, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let docker = self.engine(machine, &state).await?;
        match running_proxy(&docker, self.connections.project).await? {
            Some(proxy) => Ok(self.install_certificates(&Carrier::Entrance(machine.clone()), &proxy, &state).await?),
            None => Ok(()),
        }
    }

    pub(super) async fn replace_ordered(&self, proxy: &Proxy<Container<'_>>, state: &Snapshot) -> Result<(), RouteError> {
        let files = self.certificate_files(state);
        if files.is_empty() { Ok(()) } else { proxy.move_certificates(&named(&files.installed), &named(&files.returning), LOADS_WITHIN).await }
    }

    pub(super) async fn keep_ordered(&self, machine: &Id<{ Kind::Machine }>, proxy: &Proxy<Container<'_>>) {
        let keeping = async {
            let Some(held) = OptionFuture::from(self.preview().is_none().then(|| proxy.account())).await.transpose()?.flatten() else { return Ok(()) };
            let storage = str::from_utf8(held.expose_secret()).map_err(|error| DeploymentError::foreign(FailureClass::Defect, error))?;
            let (address, storage) = (Address::from(machine).child(Segment::Ingress), Secret::from(SecretString::from(storage)));
            if self.claim.state().ordered.get(&address) == Some(&storage) {
                return Ok(());
            }
            let recording = async |claim: &Claim| {
                let recording = claim.update(|state| {
                    state.ordered.insert(address.clone(), storage.clone());
                    Ok::<_, StateFailure>(())
                });
                Ok(recording.await?)
            };
            self.operating(&address.operation(), recording).await
        };
        let kept: Result<(), DeploymentError> = keeping.await;
        kept.unwrap_or_else(|error| tracing::warn!(%machine, error = %Report::new(error), "the certificates that its proxy ordered are not kept for a server that takes its place"));
    }

    pub(crate) async fn withdraw_certificate(&self, subject: &Hostname) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let declared = self.routed().map(|routed| &routed.hostname).collect::<BTreeSet<_>>();
        let left = state.led().filter(|host| !declared.contains(host) && state.issued_for(host).any(|(issued, _)| issued == subject)).collect::<BTreeSet<_>>();
        left.is_empty().ok_or_else(|| {
            let reason = Pending::Awaiting(format!("a former version still answers at {}", left.iter().format(", ")));
            ChangeError { address: Address::from(Segment::Route(subject.clone())).child(Segment::Certificate), request: None, fault: Fault::Unfinished(reason) }
        })?;
        let file = file(self.preview(), subject);
        let leaving = state.issued().find(|(issued, _)| *issued == subject).map(|(_, certificate)| certificate);
        let issuances = issuances(self.connections.environment, self.routed()).into_iter();
        let successors = issuances.filter(|(hostname, issuance)| matches!(issuance, Issuance::Http(_)) && state.name(hostname).is_some()).filter_map(|(hostname, _)| {
            let name = hostname.as_ref().parse::<SubjectName>().ok()?;
            leaving.filter(|certificate| certificate.answers_for(&name)).and_then(|_| hostname.as_ref().parse::<Domain>().ok())
        });
        let successors = successors.collect::<BTreeSet<_>>();
        let withdrawing = self.in_service(iter::empty(), async |state| {
            let (engines, unreached) = self.engines(&state.serving_machines().filter(|machine| self.is_declared(machine)).collect(), state).await;
            let group = self.proxies(&engines, unreached).await?;
            let replacing = at_each(&group, async |carrier, proxy| {
                proxy.install_certificates([(file.as_str().into(), None)], LOADS_WITHIN).await?;
                let ordering = successors.iter().map(async |domain| proxy.certify(domain, ORDERS_WITHIN).await.map(drop));
                let ordered = join_all(ordering).await.into_iter().collect::<Result<(), _>>();
                if let Carrier::Entrance(machine) = carrier {
                    self.keep_ordered(machine, proxy).await;
                }
                match ordered {
                    Err(refused) if leaving.is_some_and(|certificate| certificate.validity.contains(&Timestamp::now())) => {
                        proxy.install_certificates([(file.as_str().into(), leaving)], LOADS_WITHIN).await?;
                        Err(refused)
                    }
                    ordered => ordered,
                }
            });
            replacing.await
        });
        match withdrawing.await {
            Err(PublishError::Unattended) => Ok(()),
            withdrawn => Ok(withdrawn?),
        }
    }
}
