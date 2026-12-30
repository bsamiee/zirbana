use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeSet, NonEmptyIterator};
use schemars::JsonSchema;
use serde::Serialize;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Hostname;
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Segment};
use zirbana::route::{Addressed, Issuance, Visibility};
use zirbana_certificates::acme::Account;
use zirbana_certificates::{Authority, AuthorityError, Certificate, Domain, Scope, SubjectName, Trust};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_reachability::paths::{self, Transport};

use crate::DeploymentError;
use crate::changes::observation::ObservedState;
use crate::errors::{class::FailureClass, refused};
use crate::network::connectivity::Connectivity;
use crate::operator::Operator;
use crate::state::work::certificates::{CertificateRequest, IssuedCertificate, Issuer, KeyMaterial};
use crate::state::work::filesystems::{DiskExport, FilesystemMount};
use crate::state::work::{Infrastructure, Resource, Settled};
use crate::state::{Claim, Snapshot, environment_address};

// --- [MODULES] -------------------------------------------------------------------------

mod accounts;
mod orders;
mod removal;
pub(crate) mod renewals;

// --- [VALUES] --------------------------------------------------------------------------

const AUTHORITY_LIFETIME: SignedDuration = SignedDuration::from_hours(10 * 365 * 24);

const LIFETIME: SignedDuration = SignedDuration::from_hours(397 * 24);

const CLOCK_SKEW: SignedDuration = SignedDuration::from_hours(1);

const TLS_SERVERS: &[ServiceEngine] = &[ServiceEngine::Postgres, ServiceEngine::Valkey, ServiceEngine::Redis, ServiceEngine::Traefik];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EndEntity {
    pub issuer: Issuer,
    pub names: BTreeSet<SubjectName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, derive_more::Display)]
#[display("`{name} CNAME {target}`")]
pub struct Alias {
    pub name: String,
    pub target: String,
}

impl Alias {
    fn proof(domain: &Domain, zone: &DnsZone) -> Self {
        let name = domain.validation_name();
        let target = format!("{name}.{}", zone.id().domain());
        Self { name, target }
    }
}

pub(crate) struct Enrollment<'run> {
    operator: &'run Operator<'run>,
    environment: &'run Environment,
    routes: &'run [Addressed],
    claim: &'run Claim,
    account: OnceCell<Account>,
}

impl<'run> Enrollment<'run> {
    pub(crate) const fn new(operator: &'run Operator<'run>, environment: &'run Environment, routes: &'run [Addressed], claim: &'run Claim) -> Self {
        Self { operator, environment, routes, claim, account: OnceCell::const_new() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

impl Connectivity<'_> {
    pub(crate) fn takes_certificate(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> bool {
        let has_tls = self.tls_server(instance, on).hosting.engine().is_some_and(|engine| TLS_SERVERS.contains(&engine));
        has_tls && (self.is_exposed(instance) || self.certificate(instance, on).is_some() || self.state.services.has_certificate(instance.name()))
    }

    pub(crate) fn end_entities(&self) -> BTreeMap<Address, EndEntity> {
        let served = self.placement.resources.instances.iter().flat_map(|instance| instance.hosting.machines().map(move |on| (instance, on)));
        let names = served.filter(|(instance, on)| self.takes_certificate(instance, on)).map(|(instance, on)| {
            let names = if instance.hosting.sole_machine().is_some() { self.unencrypted_addresses(on) } else { self.addresses(on) };
            (self.certified(instance, on).child(Segment::Certificate), names)
        });
        let files = self.file_identities().into_iter().map(|on| (Address::from(&on).child(Segment::Certificate), self.addresses(&on)));
        let names = names.chain(files).map(|(address, names)| (address, names.into_iter().map(SubjectName::from)));
        let servers = grouped::<_, _, BTreeSet<_>>(names).into_iter().map(|(address, names)| {
            let issued = self.state.outputs::<CertificateRequest>(&address).filter(|_| names.is_empty()).map(|issued| issued.names.iter().cloned().collect());
            (address, EndEntity { issuer: Issuer::Environment, names: issued.unwrap_or(names) })
        });
        servers.chain(hostnames(self.environment, &self.placement.routes)).collect()
    }
}

pub(crate) fn issuances<'run>(environment: &'run Environment, routes: impl IntoIterator<Item = &'run Addressed>) -> BTreeMap<&'run Hostname, Issuance<'run>> {
    environment.certificates(routes).into_iter().filter_map(|(hostname, issuance)| Some((hostname, issuance.ok()?))).collect()
}

pub(crate) fn hostnames(environment: &Environment, routes: &[Addressed]) -> BTreeMap<Address, EndEntity> {
    let issued = issuances(environment, routes).into_iter().filter_map(|(hostname, issuance)| match issuance {
        Issuance::Http(_) => None,
        Issuance::Dns(account, _) => Some((Issuer::from(account), hostname)),
        Issuance::Private => Some((Issuer::Environment, hostname)),
    });
    let shared = issued.map(|(issuer, hostname)| ((issuer, (!environment.preview).then_some(hostname)), [hostname]));
    let certified = grouped::<_, _, BTreeSet<_>>(shared).into_iter().filter_map(|((issuer, _), hostnames)| {
        let subject = Address::from(Segment::Route(Hostname::clone(hostnames.first()?)));
        let names = hostnames.iter().filter_map(|hostname| hostname.as_ref().parse::<SubjectName>().ok()).collect::<Vec<_>>();
        let is_covered = |name: &SubjectName| names.iter().any(|other| other != name && other.covers(name));
        Some((subject.child(Segment::Certificate), EndEntity { issuer, names: names.iter().filter(|name| !is_covered(name)).cloned().collect() }))
    });
    certified.collect()
}

pub(crate) fn answering<'declared>(entities: &'declared BTreeMap<Address, EndEntity>, hostname: &Hostname) -> Option<&'declared Address> {
    let name = hostname.as_ref().parse::<SubjectName>().ok()?;
    let covering = entities.iter().filter(|(_, entity)| entity.names.iter().any(|own| own.covers(&name)));
    covering.max_by_key(|(_, entity)| entity.names.contains(&name)).map(|(address, _)| address)
}

pub(crate) fn delegated<'routes>(environment: &'routes Environment, routes: &'routes [Addressed]) -> BTreeMap<&'routes Hostname, Vec<Alias>> {
    let public = || routes.iter().filter(|routed| routed.route.visibility == Visibility::Public && routed.route.edge.is_none());
    let issuances = environment.certificates(public());
    let leading = public().filter(|routed| routed.zone.managed().is_none()).filter_map(|routed| {
        let Ok(Issuance::Dns(_, zone)) = issuances.get(&routed.hostname)? else { return None };
        let own = public().filter(|other| other.zone.managed().is_some() && other.hostname.wildcard_domain().is_none());
        let entrance = own.min_by_key(|other| (other.route.target != routed.route.target, &other.hostname));
        let entrance = entrance.map(|other| Alias { name: routed.hostname.to_string(), target: other.hostname.to_string() });
        let proof = Alias::proof(&routed.hostname.as_ref().parse().ok()?, zone);
        Some((&routed.hostname, iter::chain(entrance, [proof]).collect()))
    });
    leading.collect()
}

pub(crate) fn scope(environment: &Environment, routes: &[Addressed]) -> Result<NEBTreeSet<Scope>, DeploymentError> {
    let issuances = environment.certificates(routes);
    let private = routes.iter().filter(|routed| matches!(issuances.get(&routed.hostname), Some(Ok(Issuance::Private))));
    let zones = private.map(|routed| {
        let zone = routed.zone.id();
        zone.domain().to_string().parse::<Domain>().map(Scope::from).map_err(|error| refused(&zone.into(), error.to_string()))
    });
    Ok(Scope::private().into_nonempty_iter().chain(zones.collect::<Result<Vec<_>, _>>()?).collect())
}

// --- [OBSERVATION]

impl Snapshot {
    pub(crate) fn certificate(&self, subject: &Address) -> Option<&Certificate> { self.secrets::<CertificateRequest>(&subject.child(Segment::Certificate))?.certificate() }

    pub(crate) fn issued(&self) -> impl Iterator<Item = (&Hostname, &Certificate)> {
        self.records.iter().filter_map(|(address, record)| {
            let [Segment::Route(subject), Segment::Certificate] = address.segments() else { return None };
            Some((subject, record.secrets_of::<CertificateRequest>()?.certificate()?))
        })
    }

    pub(crate) fn issued_for(&self, hostname: &Hostname) -> impl Iterator<Item = (&Hostname, &Certificate)> + use<'_> {
        let name = hostname.as_ref().parse::<SubjectName>().ok();
        self.issued().filter(move |(_, certificate)| name.as_ref().is_some_and(|name| certificate.answers_for(name)))
    }

    pub(crate) fn certified(&self, hostname: &Hostname) -> Option<(&Hostname, &Certificate)> {
        self.issued_for(hostname).max_by_key(|(subject, certificate)| (*subject == hostname, *certificate.validity.end()))
    }

    pub(crate) fn authority(&self) -> Option<paths::Trust> { self.trust.as_ref().map(|trust| paths::Trust::Authority(trust.bundle())) }

    pub(crate) fn permits(&self, EndEntity { issuer, names }: &EndEntity, now: Timestamp) -> bool {
        match issuer {
            Issuer::Environment => self.trust.as_ref().is_some_and(|trust| NEBTreeSet::try_from_set(names.clone()).is_none_or(|names| trust.permits(&names, now))),
            Issuer::Public { .. } => true,
        }
    }

    pub(crate) fn observe_certificate(&self, address: &Address, EndEntity { issuer, names }: &EndEntity, now: Timestamp) -> ObservedState {
        let recorded = self.outputs::<CertificateRequest>(address).zip(self.secrets::<CertificateRequest>(address).and_then(KeyMaterial::certificate));
        recorded.map_or(ObservedState::Absent, |(issued, certificate)| {
            let names = NEBTreeSet::try_from_set(names.clone()).unwrap_or_else(|| issued.names.clone());
            let is_issued = match issuer {
                Issuer::Environment => self.trust.as_ref().is_some_and(|trust| trust.has_issued(certificate, &names, now)),
                Issuer::Public { .. } => self.work(address).and_then(CertificateRequest::work).is_some_and(|request| request.issuer == *issuer),
            };
            let fields = [("names", names.iter().all(|name| certificate.answers_for(name))), ("expires", now < self.renews_at(address, certificate)), ("issuer", is_issued)];
            fields.into_iter().filter(|(_, is_current)| !is_current).map(|(field, _)| field.to_owned()).collect::<BTreeSet<_>>().into()
        })
    }

    fn follows_trust(&self, now: Timestamp) -> bool {
        let bundles = self.caller_paths().flat_map(|(.., path)| path.endpoints.values()).filter_map(|endpoint| match &endpoint.transport {
            Transport::Tls(paths::Trust::Authority(bundle)) => Some(bundle),
            Transport::Tls(paths::Trust::Public | paths::Trust::Server(_) | paths::Trust::Unverified) | Transport::Plain => None,
        });
        let shared = self.records.values().filter_map(|record| {
            let exported = record.outputs_of::<DiskExport>().and_then(|exported| exported.identity.as_ref());
            exported.or_else(|| record.outputs_of::<FilesystemMount>()?.identity.as_ref()).map(|identity| &identity.authorities)
        });
        let mut issued = self.records.values().filter_map(|record| {
            Some((CertificateRequest::work(&record.current.as_ref()?.work)?, record.outputs_of::<CertificateRequest>()?, record.secrets_of::<CertificateRequest>()?.certificate()?))
        });
        match &self.trust {
            None | Some(Trust::Settled(_)) => false,
            Some(Trust::Introducing { current, next }) => {
                let is_adopted = self.leases().all(|(.., lease)| !lease.holds_former());
                is_adopted && bundles.chain(shared).filter(|bundle| bundle.contains(current.certificate())).all(|bundle| bundle.contains(next.certificate()))
            }
            Some(trust @ Trust::Retiring { .. }) => issued.all(|(CertificateRequest { issuer }, IssuedCertificate { names, .. }, certificate)| match issuer {
                Issuer::Environment => trust.is_current(certificate, names, now),
                Issuer::Public { .. } => true,
            }),
        }
    }
}

// --- [ISSUANCE]

impl Enrollment<'_> {
    pub(crate) async fn issue(&self, entity: Option<EndEntity>, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (change, state, now) = (step.change, self.claim.state(), Timestamp::now());
        let (address, is_open) = (&change.address, step.receipt().is_some());
        let CertificateRequest { issuer } = CertificateRequest::work(&change.work).ok_or_else(|| refused(address, "asks for no certificate"))?;
        let entity = entity.filter(|entity| entity.issuer == *issuer);
        let is_current = !is_open && entity.as_ref().is_some_and(|entity| state.observe_certificate(address, entity, now) == ObservedState::Current);
        if let Some(outputs) = step.current().filter(|_| is_current) {
            return Ok(outputs.clone());
        }
        let nameless = || refused(address, "has no name yet, as no machine of it reported an address that others reach");
        let names = entity.map(|EndEntity { names, .. }| NEBTreeSet::try_from_set(names).ok_or_else(nameless)).transpose()?;
        let certificate = match (issuer, &names) {
            (Issuer::Environment, Some(names)) => {
                step.admit().await?;
                let environment = EnvironmentAddress { backend: self.operator.document.backend.clone(), environment: self.environment.id.clone() };
                let trust = self.claim.trust(&environment, &scope(self.environment, self.routes)?, names, now).await?;
                trust.issue(names, &(now - CLOCK_SKEW..=now + LIFETIME)).map_err(|error| unissued(address, error))?
            }
            (Issuer::Public { .. }, names) if names.is_some() || is_open => self.order(names.as_ref(), step).await?,
            (Issuer::Environment | Issuer::Public { .. }, _) => return Err(refused(address, "belongs to nothing that answers with a certificate")),
        };
        let names = names.or_else(|| NEBTreeSet::try_from_set(certificate.names.clone())).ok_or_else(|| refused(address, "names nothing in its certificate"))?;
        Ok(CertificateRequest::complete(IssuedCertificate::new(names, &certificate), KeyMaterial::Issued(certificate)))
    }
}

impl Claim {
    async fn trust(&self, environment: &EnvironmentAddress, scope: &NEBTreeSet<Scope>, names: &NEBTreeSet<SubjectName>, now: Timestamp) -> Result<Trust, DeploymentError> {
        let record = environment_address();
        let is_whole = self.writes(&record);
        let stands = |trust: &Trust| trust.permits(names, now) && !(is_whole && trust.needs_next(scope, now));
        match self.state().trust.clone().filter(stands) {
            Some(trust) => Ok(trust),
            None => {
                let next = Authority::new(&environment.to_string(), scope.clone(), &(now - CLOCK_SKEW..=now + AUTHORITY_LIFETIME)).map_err(|error| unissued(&record, error))?;
                let introducing = self.update(|state| {
                    let trust = match state.trust.take() {
                        None => Trust::Settled(next),
                        Some(trust) if stands(&trust) => trust,
                        Some(trust) => trust.introduce(next).unwrap_or_else(|unchanged| *unchanged),
                    };
                    state.trust = Some(trust.clone());
                    Ok::<_, DeploymentError>(trust)
                });
                introducing.await
            }
        }
    }

    pub(crate) async fn advance_trust(&self) -> Result<(), DeploymentError> {
        let now = Timestamp::now();
        let is_changing = self.state().trust.as_ref().is_some_and(|trust| !matches!(trust, Trust::Settled(_)));
        let advancing = is_changing.then(async || {
            self.current().await?;
            let advancing = self.update(|state| {
                let introduced = if let Some(Trust::Introducing { next, .. }) = &state.trust { Some(Uuid::new_v5(&Uuid::NAMESPACE_OID, next.certificate().as_bytes())) } else { None };
                introduced.into_iter().for_each(|rotation| state.reissue_leases(rotation));
                let follows = state.follows_trust(now);
                state.trust = state.trust.take().map(|trust| if follows { trust.advance() } else { trust });
                Ok::<_, DeploymentError>(())
            });
            advancing.await
        });
        OptionFuture::from(advancing).await.unwrap_or(Ok(()))
    }
}

fn unissued(address: &Address, error: AuthorityError) -> DeploymentError {
    match error {
        AuthorityError::OutOfScope { .. } | AuthorityError::Expired { .. } =>
            refused(address, format!("{error}. The authority of the environment is being replaced, which ends with an `apply` of the whole environment. The one after it can issue this")),
        AuthorityError::Unsigned(_) | AuthorityError::Unusable(_) => DeploymentError::foreign(FailureClass::Defect, error),
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use accounts::{account_address, deactivate};
pub(crate) use removal::left;
pub(crate) use renewals::renew;
