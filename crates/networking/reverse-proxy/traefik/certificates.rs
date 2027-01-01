use core::{iter, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{EitherOrBoth, Itertools, chain};
use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretSlice};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use zirbana_certificates::{Certificate, Domain, SubjectName};

use super::configuration::{File, Marker, decode, host_rule};
use super::runtime::LoadedConfiguration;
use super::startup::Resolver;
use super::{Host, Proxy, RouteError, poll_until};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::From)]
pub enum CertificateName<'name> {
    Default,
    #[from]
    Named(&'name str),
}

impl CertificateName<'_> {
    pub(super) fn file(self) -> String {
        match self {
            Self::Default => "certificate".to_owned(),
            Self::Named(name) => format!("{name}.certificate"),
        }
    }

    pub(super) fn document(self, certificate: &Certificate) -> File {
        let pair = json!({ "certFile": certificate.chain, "keyFile": certificate.key.expose_secret() });
        let (name, tls) = match self {
            Self::Default => (None, json!({ "stores": { "default": { "defaultCertificate": pair } } })),
            Self::Named(name) => (Some(name.to_owned()), json!({ "certificates": [pair] })),
        };
        File::new(&self.file(), &Marker::Certificate { name, fingerprint: certificate.fingerprint() }, [("tls", tls)])
    }
}

// --- [OBSERVATION]

#[derive(Debug, Deserialize)]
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
#[non_exhaustive]
pub struct CertificateChanges<'files> {
    pub files: BTreeMap<CertificateName<'files>, Option<&'files Certificate>>,
    pub forgotten: BTreeSet<SubjectName>,
    pub overlapping: BTreeSet<SubjectName>,
    pub stops: bool,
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
    certificate: String,
    key: String,
    #[serde(flatten)]
    contents: Map<String, Value>,
}

impl OrderedCertificate {
    fn read(&self) -> Option<Certificate> {
        let [chain, key] = [&self.certificate, &self.key].map(|encoded| STANDARD.decode(encoded).ok());
        str::from_utf8(&[chain?, key?].join(&b'\n')).ok()?.parse().ok()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl LoadedConfiguration {
    pub fn certificate(&self, host: &Domain) -> Option<&ServedCertificate> {
        let (default, named): (Vec<_>, Vec<_>) = self.certificates.iter().partition(|certificate| {
            let files = self.installed_certificates().filter(|(_, installed)| installed.is_some_and(|installed| installed.fingerprint == certificate.fingerprint));
            files.map(|(name, _)| name).eq([CertificateName::Default])
        });
        let offered = named.into_iter().filter(|certificate| certificate.is_offered(host)).max_set_by_key(|certificate| certificate.names().join(","));
        let chosen = match offered.as_slice() {
            [] => default,
            [_, ..] => offered,
        };
        chosen.into_iter().exactly_one().ok().filter(|certificate| certificate.covers(host))
    }

    pub fn installed_certificates(&self) -> impl Iterator<Item = (CertificateName<'_>, Option<&ServedCertificate>)> {
        self.markers().filter_map(|marker| {
            let Marker::Certificate { name, fingerprint } = marker else { return None };
            let served = self.certificates.iter().find(|certificate| certificate.fingerprint == *fingerprint);
            Some((name.as_deref().map_or(CertificateName::Default, CertificateName::Named), served))
        })
    }

    pub fn ordered_names(&self) -> BTreeSet<SubjectName> {
        let awaited = self.markers().filter_map(|marker| if let Marker::Order(host) = marker { Some(host.clone().into()) } else { None });
        self.held.iter().flat_map(|certificate| &certificate.names).cloned().chain(awaited).collect()
    }

    pub fn certificate_changes<'files>(
        &'files self,
        desired: impl IntoIterator<Item = (CertificateName<'files>, &'files Certificate)>,
        is_leaving: impl Fn(CertificateName<'_>) -> bool,
        is_forgotten: impl Fn(&SubjectName) -> bool,
    ) -> CertificateChanges<'files> {
        let (desired, installed) = (desired.into_iter().collect::<BTreeMap<_, _>>(), self.installed_certificates().collect::<BTreeMap<_, _>>());
        let (forgotten, kept): (BTreeSet<_>, BTreeSet<_>) = self.ordered_names().into_iter().partition(is_forgotten);
        let overlapping = kept.into_iter().filter(|name| desired.values().any(|certificate| certificate.answers_for(name))).collect::<BTreeSet<_>>();
        let files = desired.into_iter().merge_join_by(installed, |(name, _), (other, _)| name.cmp(other)).filter_map(|pair| match pair {
            EitherOrBoth::Left((name, certificate)) => Some((name, Some(certificate))),
            EitherOrBoth::Both((name, certificate), (_, installed)) => {
                let is_current = installed.is_some_and(|installed| installed.fingerprint == certificate.fingerprint());
                (!is_current).then_some((name, Some(certificate)))
            }
            EitherOrBoth::Right((name, _)) => is_leaving(name).then_some((name, None)),
        });
        let is_free = |certificate: &Certificate| !overlapping.iter().any(|name| certificate.answers_for(name));
        let files = files.filter(|(_, certificate)| certificate.is_none_or(is_free)).collect();
        let stops = self.held.iter().any(|certificate| !certificate.names.is_disjoint(&forgotten));
        CertificateChanges { files, forgotten, overlapping, stops }
    }

    fn issued(&self, host: &Domain) -> Option<&Certificate> {
        let (name, now) = (SubjectName::from(host.clone()), Timestamp::now());
        self.held.iter().find(|certificate| certificate.answers_for(&name) && now < *certificate.validity.end())
    }
}

// --- [INSTALLATION]

impl<H: Host> Proxy<H> {
    pub async fn install_certificates(&self, CertificateChanges { files, forgotten, stops, .. }: &CertificateChanges<'_>, within: Duration) -> Result<(), RouteError> {
        let orders = forgotten.iter().filter_map(|name| if let SubjectName::Dns(host) = name { Some((order_file(host), None)) } else { None });
        let certificates = files.iter().map(|(name, certificate)| (name.file(), certificate.map(|certificate| name.document(certificate))));
        let written = self.load(&certificates.chain(orders).collect(), within).await?;
        let loaded = if *stops { Some(self.forget(forgotten, within).await?) } else { written };

        let served = loaded.iter().flat_map(|loaded| &loaded.certificates).map(|certificate| certificate.fingerprint.as_str()).collect::<BTreeSet<_>>();
        let unserved = files.iter().filter(|(_, certificate)| certificate.is_some_and(|certificate| !served.contains(certificate.fingerprint().as_str())));
        let files = unserved.map(|(name, _)| self.path(&name.file())).collect::<Vec<_>>();
        if files.is_empty() {
            return Ok(());
        }
        let refused = self.logged_errors(&[("message", "Unable to parse certificate")]).await;
        let shadowed = refused.is_empty().then(|| "another file holds a certificate for the same names".to_owned());
        Err(RouteError::Unloaded { files, reasons: refused.into_values().chain(shadowed).collect() })
    }

    async fn forget(&self, names: &BTreeSet<SubjectName>, within: Duration) -> Result<LoadedConfiguration, RouteError> {
        let mut resolvers = self.resolvers().await?;
        if let Some(certificates) = resolvers.get_mut(Resolver::NAME).and_then(|account| account.certificates.as_mut()) {
            certificates.retain(|ordered| ordered.read().is_none_or(|certificate| certificate.names.is_disjoint(names)));
        }
        self.import_account(&json!(resolvers).to_string().into_bytes().into()).await?;
        self.answering(within).await
    }
}

// --- [ORDERS]

impl<H: Host> Proxy<H> {
    pub async fn account(&self) -> Result<Option<SecretSlice<u8>>, RouteError> {
        let account = self.host.read(&self.account_path()).await?.map(SecretSlice::from);
        Ok(account.filter(|account| !account.expose_secret().trim_ascii().is_empty()))
    }

    pub async fn import_account(&self, account: &SecretSlice<u8>) -> Result<(), RouteError> { self.host.restart_with(&BTreeMap::from([(self.account_path(), account.clone())])).await }

    pub async fn certify(&self, host: &Domain, within: Duration) -> Result<Certificate, RouteError> {
        let loaded = self.loaded().await?;
        let ordered = match loaded.issued(host) {
            Some(certificate) => Ok(certificate.clone()),
            None => self.order(host, &loaded, within).await,
        };
        let removed = self.cancel_order(host).await;
        ordered.and_then(|certificate| removed.map(|()| certificate))
    }

    pub async fn cancel_order(&self, host: &Domain) -> Result<(), RouteError> { self.host.write(&BTreeMap::from([(self.path(&order_file(host)), None)])).await }

    fn account_path(&self) -> String { format!("{}/{}", self.directory, Resolver::STORAGE) }

    async fn resolvers(&self) -> Result<BTreeMap<String, Account>, RouteError> { Ok(self.account().await?.map(|account| decode(account.expose_secret())).transpose()?.unwrap_or_default()) }

    pub(super) async fn held(&self) -> Result<Vec<Certificate>, RouteError> {
        let certificates = self.resolvers().await?.remove(Resolver::NAME).and_then(|account| account.certificates);
        Ok(certificates.iter().flatten().filter_map(OrderedCertificate::read).collect())
    }

    async fn order(&self, host: &Domain, loaded: &LoadedConfiguration, within: Duration) -> Result<Certificate, RouteError> {
        let uncertified = |reasons| RouteError::Uncertified { host: host.to_string(), reasons };
        loaded.orders_certificates().ok_or(RouteError::ResolverAbsent)?;
        (!host.is_wildcard()).ok_or_else(|| uncertified(vec!["nobody can prove a wildcard over HTTP".to_owned()]))?;

        let (file, answer) = (order_file(host), format!("order/{host}"));
        let rule = format!(r#"{} && PathPrefix("/.well-known/acme-challenge/")"#, host_rule(host.as_ref()));
        let answering = json!({ "routers": { &answer: { "rule": rule, "priority": 1_u64 << 32, "service": "acme-http@internal" } } });
        let store = format!("{answer}/{}", Timestamp::now().as_nanosecond());
        let ordering = json!({ "stores": { store: { "defaultGeneratedCert": { "resolver": Resolver::NAME, "domain": { "main": host } } } } });
        let document = |ordering: Option<&Value>| {
            let sections = chain!([("http", answering.clone())], ordering.map(|tls| ("tls", tls.clone())));
            BTreeMap::from([(file.clone(), Some(File::new(&file, &Marker::Order(host.clone()), sections)))])
        };
        let (orders, answers) = (document(Some(&ordering)), document(None));

        let errors = async || self.logged_errors(&[("tlsStoreName", format!("{answer}/").as_str()), ("message", "Unable to obtain ACME certificate")]).await;
        let earlier = errors().await;
        let started = Instant::now();
        let left = |until: Duration| until.saturating_sub(started.elapsed());
        let issuing = stream::iter(attempts(within)).then(async |until| {
            let ordered = self.load(&orders, left(within)).await;
            let answered = self.upload(&answers, left(within)).await;
            ordered.and(answered)?;
            poll_until(left(until), async || Ok(self.loaded().await?.issued(host).cloned()), Option::is_some).await
        });
        match pin!(issuing.try_filter_map(async |issued| Ok(issued))).try_next().await? {
            Some(certificate) => Ok(certificate),
            None => Err(uncertified(errors().await.into_iter().filter(|(store, _)| !earlier.contains_key(store)).map(|(_, reason)| reason).collect())),
        }
    }
}

fn attempts(within: Duration) -> impl Iterator<Item = Duration> {
    const SHORTEST: Duration = Duration::from_secs(20);
    const LONGEST: Duration = Duration::from_mins(12);
    let ends = iter::successors(Some(SHORTEST), |end| Some((*end * 5).min(*end + LONGEST)));
    ends.take_while(move |end| *end + SHORTEST <= within).chain([within])
}

fn order_file(host: &Domain) -> String { format!("order-{}", hex::encode(Sha256::digest(host.to_string()))) }
