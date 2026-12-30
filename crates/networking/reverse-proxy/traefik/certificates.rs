use core::{iter, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::{EitherOrBoth, Itertools};
use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretSlice};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use zirbana_certificates::{Certificate, Domain, SubjectName};

use super::configuration::{Router, Routes, Section, Service, Tls, decode, host_rule, render};
use super::runtime::LoadedConfiguration;
use super::startup::{Resolver, Startup};
use super::{Administration, Host, Proxy, RouteError, poll_until};

// --- [VALUES] --------------------------------------------------------------------------

const ORDER: &str = "order/";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [NAMES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::From)]
pub enum CertificateName<'name> {
    Default,
    #[from]
    Named(&'name str),
}

impl<'name> CertificateName<'name> {
    const FILE: &'static str = "certificate";

    fn file(self) -> String {
        match self {
            Self::Default => Self::FILE.to_owned(),
            Self::Named(name) => format!("{name}.{}", Self::FILE),
        }
    }

    fn of(file: &'name str) -> Option<Self> {
        match file.strip_suffix(Self::FILE)? {
            "" => Some(Self::Default),
            name => name.strip_suffix('.').map(Self::Named),
        }
    }
}

// --- [OBSERVATION]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServedCertificate {
    #[serde(rename = "name")]
    pub fingerprint: String,
    common_name: String,
    sans: Vec<String>,
    pub not_before: Timestamp,
    pub not_after: Timestamp,
}

impl ServedCertificate {
    #[must_use]
    pub fn is_valid(&self, at: Timestamp) -> bool { (self.not_before..=self.not_after).contains(&at) }

    fn covers(&self, host: &Domain) -> bool { self.sans.iter().any(|name| name.parse::<Domain>().is_ok_and(|own| own.covers(host))) }

    fn is_offered(&self, host: &Domain) -> bool {
        let host: &str = host.as_ref();
        let wildcard = host.split_once('.').map(|(_, parent)| format!("*.{parent}"));
        self.names().iter().any(|name| name == host || Some(name) == wildcard.as_ref())
    }

    fn names(&self) -> Vec<String> {
        let common = (!self.common_name.is_empty()).then_some(&self.common_name);
        let alternative = self.sans.iter().filter(|name| **name != self.common_name);
        common.into_iter().chain(alternative).map(|name| name.to_ascii_lowercase()).sorted_unstable().collect()
    }
}

#[derive(Debug)]
pub struct Certificates {
    pub(super) loaded: LoadedConfiguration,
    served: Vec<ServedCertificate>,
}

impl Certificates {
    #[must_use]
    pub fn served(&self, host: &Domain) -> Option<&ServedCertificate> {
        let (default, named): (Vec<_>, Vec<_>) = self.served.iter().partition(|certificate| self.names(certificate).eq([CertificateName::Default]));
        let offered = named.into_iter().filter(|certificate| certificate.is_offered(host)).max_set_by_key(|certificate| certificate.names().join(","));
        let chosen = match offered.as_slice() {
            [] => default,
            [_, ..] => offered,
        };
        chosen.into_iter().exactly_one().ok().filter(|certificate| certificate.covers(host))
    }

    fn valid(&self, host: &Domain) -> Option<ServedCertificate> { self.served(host).filter(|certificate| certificate.is_valid(Timestamp::now())).cloned() }

    pub fn installed(&self) -> impl Iterator<Item = (CertificateName<'_>, Option<&ServedCertificate>)> {
        self.loaded.markers().filter_map(|(file, marker)| {
            let (name, fingerprint) = (CertificateName::of(file)?, marker.first()?.key());
            Some((name, self.served.iter().find(|certificate| certificate.fingerprint == fingerprint)))
        })
    }

    fn names(&self, certificate: &ServedCertificate) -> impl Iterator<Item = CertificateName<'_>> {
        self.installed().filter(move |(_, installed)| installed.is_some_and(|installed| installed.fingerprint == certificate.fingerprint)).map(|(name, _)| name)
    }

    pub fn ordered(&self) -> impl Iterator<Item = SubjectName> {
        let issued = self.served.iter().filter(|certificate| self.names(certificate).next().is_none()).flat_map(ServedCertificate::names);
        let awaited = self.loaded.routers().filter_map(|router| router.strip_prefix(ORDER)?.split('/').next()).map(str::to_owned);
        issued.chain(awaited).filter_map(|name| name.parse::<SubjectName>().ok())
    }

    pub fn changes<'files>(
        &'files self,
        desired: impl IntoIterator<Item = (CertificateName<'files>, &'files Certificate)>,
        is_leaving: impl Fn(CertificateName<'_>) -> bool,
    ) -> BTreeMap<CertificateName<'files>, Option<&'files Certificate>> {
        let desired = desired.into_iter().collect::<BTreeMap<_, _>>();
        let installed = self.installed().collect::<BTreeMap<_, _>>();
        let changes = desired.into_iter().merge_join_by(installed, |(name, _), (other, _)| name.cmp(other)).filter_map(|pair| match pair {
            EitherOrBoth::Left((name, certificate)) => Some((name, Some(certificate))),
            EitherOrBoth::Both((name, certificate), (_, installed)) => {
                let is_current = installed.is_some_and(|installed| installed.fingerprint == certificate.fingerprint());
                (!is_current).then_some((name, Some(certificate)))
            }
            EitherOrBoth::Right((name, _)) => is_leaving(name).then_some((name, None)),
        });
        changes.collect()
    }
}

// --- [FILES]

#[derive(Serialize)]
struct Document<'certificate> {
    http: Section,
    tls: TlsSection<'certificate>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum TlsSection<'certificate> {
    Certificates([KeyPair<'certificate>; 1]),
    Stores { default: DefaultStore<'certificate> },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DefaultStore<'certificate> {
    default_certificate: KeyPair<'certificate>,
}

#[derive(Serialize)]
struct KeyPair<'certificate> {
    #[serde(rename = "certFile")]
    chain: &'certificate str,
    #[serde(rename = "keyFile")]
    key: &'certificate str,
}

// --- [ACCOUNT]

#[derive(Default, Serialize, Deserialize)]
struct Account {
    #[serde(rename = "Certificates")]
    certificates: Option<Vec<OrderedCertificate>>,
    #[serde(flatten)]
    contents: Map<String, Value>,
}

#[derive(Serialize, Deserialize)]
struct OrderedCertificate {
    domain: OrderedDomain,
    #[serde(flatten)]
    contents: Map<String, Value>,
}

#[derive(Serialize, Deserialize)]
struct OrderedDomain {
    main: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sans: Vec<String>,
}

impl OrderedDomain {
    fn names(&self) -> BTreeSet<SubjectName> { iter::once(&self.main).chain(&self.sans).filter_map(|name| name.parse().ok()).collect() }
}

impl From<&Certificate> for OrderedCertificate {
    fn from(certificate: &Certificate) -> Self {
        let mut names = certificate.names.iter().map(ToString::to_string);
        let domain = OrderedDomain { main: names.next().unwrap_or_default(), sans: names.collect() };
        let encoded = [("certificate", certificate.chain.as_str()), ("key", certificate.key.expose_secret())].map(|(field, pem)| (field.to_owned(), Value::from(STANDARD.encode(pem))));
        Self { domain, contents: encoded.into_iter().chain([("Store".to_owned(), Value::from("default"))]).collect() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

impl Startup<'_> {
    pub fn files(&self) -> Result<BTreeMap<String, SecretSlice<u8>>, RouteError> {
        self.certificates.iter().map(|&(name, certificate)| Ok((format!("{}/{}", self.directory, Routes::file_name(&name.file())), document(name, certificate)?))).collect()
    }
}

fn document(name: CertificateName<'_>, certificate: &Certificate) -> Result<SecretSlice<u8>, RouteError> {
    let http = Section { services: BTreeMap::from([(name.file(), marker(certificate))]), ..Section::default() };
    let pair = KeyPair { chain: &certificate.chain, key: certificate.key.expose_secret() };
    let tls = match name {
        CertificateName::Default => TlsSection::Stores { default: DefaultStore { default_certificate: pair } },
        CertificateName::Named(_) => TlsSection::Certificates([pair]),
    };
    Ok(render(&Document { http, tls })?.into_bytes().into())
}

fn marker(certificate: &Certificate) -> Service { Service::marker([certificate.fingerprint(), hex::encode(Sha256::digest(&certificate.chain))]) }

impl<H: Host> Proxy<H> {
    // --- [OBSERVATION]

    pub async fn certificates(&self) -> Result<Certificates, RouteError> {
        let (loaded, served) = future::join(self.loaded(), self.served()).await;
        Ok(Certificates { loaded: loaded?, served: served? })
    }

    async fn served(&self) -> Result<Vec<ServedCertificate>, RouteError> { self.get_json(&format!("certificates?per_page={}", i32::MAX)).await }

    // --- [INSTALLATION]

    pub async fn install_certificates<'files>(&self, certificates: impl IntoIterator<Item = (CertificateName<'files>, Option<&'files Certificate>)>, within: Duration) -> Result<(), RouteError> {
        let certificates = certificates.into_iter().map(|(name, certificate)| (name.file(), (name, certificate))).collect::<BTreeMap<_, _>>();
        if certificates.is_empty() {
            return Ok(());
        }
        let is_covered = |name: &SubjectName| certificates.values().filter_map(|(_, certificate)| *certificate).any(|certificate| certificate.answers_for(name));
        let names = self.certificates().await?.ordered().filter(is_covered).collect::<BTreeSet<_>>();
        names.is_empty().ok_or(RouteError::Overlapping { names })?;
        let contents = certificates.iter().map(|(file, &(name, certificate))| Ok((self.path(file), certificate.map(|certificate| document(name, certificate)).transpose()?)));
        let contents = contents.collect::<Result<BTreeMap<_, _>, RouteError>>()?;
        let is_loaded = |loaded: &LoadedConfiguration| certificates.iter().all(|(file, (_, certificate))| loaded.is_marked(file, certificate.map(marker).as_ref()));
        self.load(contents, within, |loaded| is_loaded(loaded).then(Vec::new)).await?;

        let served = self.served().await?.into_iter().map(|certificate| certificate.fingerprint).collect::<BTreeSet<_>>();
        let unserved = certificates.iter().filter(|(_, (_, certificate))| certificate.is_some_and(|certificate| !served.contains(&certificate.fingerprint())));
        let files = unserved.map(|(file, _)| self.path(file)).collect::<Vec<_>>();
        match files.as_slice() {
            [] => Ok(()),
            _ => {
                let refused = self.logged_errors("message", |message| message.starts_with("Unable to parse certificate")).await;
                let shadowed = refused.is_empty().then(|| "another file holds a certificate for the same names".to_owned());
                Err(RouteError::Unloaded { files, reasons: refused.into_values().chain(shadowed).collect() })
            }
        }
    }

    // --- [ORDERS]

    pub async fn account(&self) -> Result<Option<SecretSlice<u8>>, RouteError> {
        let account = self.host.read(&self.account_path()).await?.map(SecretSlice::from);
        Ok(account.filter(|account| !account.expose_secret().trim_ascii().is_empty()))
    }

    pub async fn discard_ordered(&self, names: &BTreeSet<SubjectName>) -> Result<(), RouteError> {
        match self.reassigned(names, &[]).await? {
            Some(account) => self.host.write(&BTreeMap::from([(self.account_path(), Some(account))])).await,
            None => Ok(()),
        }
    }

    pub(super) async fn reassigned(&self, leaving: &BTreeSet<SubjectName>, joining: &[&Certificate]) -> Result<Option<SecretSlice<u8>>, RouteError> {
        let account = self.account().await?;
        let mut resolvers = account.map(|account| decode::<BTreeMap<String, Account>>(account.expose_secret())).transpose()?.unwrap_or_default();
        let Account { certificates, contents } = resolvers.remove(Resolver::NAME).unwrap_or_default();
        let (left, kept): (Vec<_>, Vec<_>) = certificates.into_iter().flatten().partition(|certificate| !certificate.domain.names().is_disjoint(leaving));
        let held = kept.iter().map(|certificate| certificate.domain.names()).collect::<BTreeSet<_>>();
        let joined = joining.iter().filter(|certificate| !held.contains(&certificate.names)).map(|certificate| OrderedCertificate::from(*certificate)).collect::<Vec<_>>();
        let is_changed = !(left.is_empty() && joined.is_empty());
        resolvers.extend([(Resolver::NAME.to_owned(), Account { certificates: Some(kept.into_iter().chain(joined).collect()), contents })]);
        Ok(is_changed.then(|| serde_json::to_vec(&resolvers)).transpose()?.map(SecretSlice::from))
    }

    pub(super) fn account_path(&self) -> String { format!("{}/{}", self.directory, Resolver::STORAGE) }

    pub async fn certify(&self, host: &Domain, within: Duration) -> Result<ServedCertificate, RouteError> {
        let certificates = self.certificates().await?;
        let is_installed = certificates.installed().any(|(_, installed)| installed.is_some_and(|installed| installed.covers(host)));
        let ordered = match certificates.valid(host) {
            _ if is_installed => Err(RouteError::Overlapping { names: BTreeSet::from([host.clone().into()]) }),
            Some(certificate) => Ok(certificate),
            None => self.order(host, &certificates.loaded, within).await,
        };
        let removed = self.cancel_order(host).await;
        ordered.and_then(|certificate| removed.map(|()| certificate))
    }

    pub async fn cancel_order(&self, host: &Domain) -> Result<(), RouteError> { self.host.write(&BTreeMap::from([(self.path(&order_file(host.as_ref())), None)])).await }

    async fn order(&self, host: &Domain, loaded: &LoadedConfiguration, within: Duration) -> Result<ServedCertificate, RouteError> {
        let host_name: &str = host.as_ref();
        loaded.orders_certificates().ok_or(RouteError::ResolverAbsent)?;
        require_provable(&host.clone().into())?;

        let (file, rule) = (order_file(host_name), host_rule(host_name));
        let answer = format!("{ORDER}{host}");
        let order = format!("{answer}/{}", Timestamp::now().as_nanosecond());
        let answering = Router { rule: format!(r#"{rule} && PathPrefix("/.well-known/acme-challenge/")"#), priority: 1 << 32, service: "acme-http@internal".to_owned(), ..Router::default() };
        let ordering = Router {
            entry_points: BTreeSet::from([Administration::ENTRY_POINT.to_owned()]),
            rule,
            priority: 1,
            service: "noop@internal".to_owned(),
            tls: Some(Tls { cert_resolver: Some(Resolver::NAME.to_owned()) }),
            ..Router::default()
        };
        let routes = |routers| Routes { http: Section { routers, ..Section::default() }, ..Routes::default() };
        let answers = routes(BTreeMap::from([(answer.clone(), answering.clone())])).contents(&file)?.map(SecretSlice::from);
        let answers = BTreeMap::from([(self.path(&file), answers)]);
        let orders = routes(BTreeMap::from([(answer.clone(), answering), (order, ordering)]));

        let errors = async || self.logged_errors("routerName", |router| router.strip_prefix(&answer).is_some_and(|stamp| stamp.starts_with('/'))).await;
        let earlier = errors().await;
        let started = Instant::now();
        let left = |until: Duration| until.saturating_sub(started.elapsed());
        let issuing = stream::iter(attempts(within)).then(async |until| {
            let ordered = self.install([(file.as_str(), &orders)], left(within)).await;
            let answered = self.host.write(&answers).await;
            ordered.and(answered)?;
            poll_until(left(until), async || Ok(self.certificates().await?.valid(host)), Option::is_some).await
        });
        match pin!(issuing.try_filter_map(async |issued| Ok(issued))).try_next().await? {
            Some(certificate) => Ok(certificate),
            None => {
                let reasons = errors().await.into_iter().filter(|(router, _)| !earlier.contains_key(router)).map(|(_, reason)| reason).collect();
                Err(RouteError::Uncertified { host: host.to_string(), reasons })
            }
        }
    }
}

pub(super) fn require_provable(name: &SubjectName) -> Result<(), RouteError> {
    let is_provable = matches!(name, SubjectName::Dns(host) if !AsRef::<str>::as_ref(host).starts_with("*."));
    is_provable.ok_or_else(|| RouteError::Uncertified { host: name.to_string(), reasons: vec!["nobody can prove a wildcard or an address over HTTP".to_owned()] })
}

fn attempts(within: Duration) -> impl Iterator<Item = Duration> {
    const SHORTEST: Duration = Duration::from_secs(20);
    const LONGEST: Duration = Duration::from_mins(12);
    let ends = iter::successors(Some(SHORTEST), |end| Some((*end * 5).min(*end + LONGEST)));
    ends.take_while(move |end| *end + SHORTEST <= within).chain([within])
}

fn order_file(host: &str) -> String { format!("order-{}", hex::encode(Sha256::digest(host))) }
