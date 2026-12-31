use core::{iter, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::{EitherOrBoth, Itertools};
use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretSlice};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use zirbana_certificates::{Certificate, Domain, SubjectName};

use super::configuration::{File, Marker, decode, host_rule};
use super::runtime::LoadedConfiguration;
use super::startup::{Resolver, Startup};
use super::{Administration, Host, Proxy, RouteError, poll_until};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [NAMES]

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
    loaded: LoadedConfiguration,
    served: Vec<ServedCertificate>,
}

impl Certificates {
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
        self.loaded.markers().filter_map(|marker| {
            let Marker::Certificate { name, fingerprint } = marker else { return None };
            let served = self.served.iter().find(|certificate| certificate.fingerprint == *fingerprint);
            Some((name.as_deref().map_or(CertificateName::Default, CertificateName::Named), served))
        })
    }

    fn names(&self, certificate: &ServedCertificate) -> impl Iterator<Item = CertificateName<'_>> {
        self.installed().filter(move |(_, installed)| installed.is_some_and(|installed| installed.fingerprint == certificate.fingerprint)).map(|(name, _)| name)
    }

    pub fn ordered(&self) -> impl Iterator<Item = SubjectName> {
        let issued = self.served.iter().filter(|certificate| self.names(certificate).next().is_none()).flat_map(ServedCertificate::names);
        let awaited = self.loaded.markers().filter_map(|marker| if let Marker::Order(host) = marker { Some(host.clone().into()) } else { None });
        issued.filter_map(|name| name.parse::<SubjectName>().ok()).chain(awaited)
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

impl<H: Host> Proxy<H> {
    // --- [OBSERVATION]

    pub async fn certificates(&self) -> Result<Certificates, RouteError> {
        let (loaded, served) = future::join(self.loaded(), self.served()).await;
        Ok(Certificates { loaded: loaded?, served: served? })
    }

    async fn served(&self) -> Result<Vec<ServedCertificate>, RouteError> { self.get_json(&format!("certificates?per_page={}", i32::MAX)).await }

    // --- [INSTALLATION]

    pub async fn install_certificates<'files>(&self, certificates: impl IntoIterator<Item = (CertificateName<'files>, Option<&'files Certificate>)>, within: Duration) -> Result<(), RouteError> {
        let certificates = certificates.into_iter().collect::<BTreeMap<_, _>>();
        if certificates.is_empty() {
            return Ok(());
        }
        let is_covered = |name: &SubjectName| certificates.values().flatten().any(|certificate| certificate.answers_for(name));
        let names = self.certificates().await?.ordered().filter(is_covered).collect::<BTreeSet<_>>();
        names.is_empty().ok_or(RouteError::Overlapping { names })?;
        self.load(&certificates.iter().map(|(name, certificate)| (name.file(), certificate.map(|certificate| name.document(certificate)))).collect(), within).await?;

        let served = self.served().await?.into_iter().map(|certificate| certificate.fingerprint).collect::<BTreeSet<_>>();
        let unserved = certificates.iter().filter(|(_, certificate)| certificate.is_some_and(|certificate| !served.contains(&certificate.fingerprint())));
        let files = unserved.map(|(name, _)| self.path(&name.file())).collect::<Vec<_>>();
        if files.is_empty() {
            return Ok(());
        }
        let refused = self.logged_errors("message", |message| message.starts_with("Unable to parse certificate")).await;
        let shadowed = refused.is_empty().then(|| "another file holds a certificate for the same names".to_owned());
        Err(RouteError::Unloaded { files, reasons: refused.into_values().chain(shadowed).collect() })
    }

    pub async fn move_certificates(&self, to_files: &[(CertificateName<'_>, &Certificate)], to_resolver: &[(CertificateName<'_>, &Certificate)], within: Duration) -> Result<(), RouteError> {
        let (current, now) = (self.certificates().await?, Timestamp::now());
        let joining = to_resolver.iter().map(|(_, certificate)| *certificate).filter(|certificate| certificate.validity.contains(&now)).collect::<Vec<_>>();
        let names = joining.iter().flat_map(|certificate| &certificate.names).collect::<BTreeSet<_>>();
        let is_filed = |name: &SubjectName| to_files.iter().any(|(_, certificate)| certificate.answers_for(name));
        let contested = names.iter().filter(|name| is_filed(name)).map(|name| (*name).clone()).collect::<BTreeSet<_>>();
        contested.is_empty().ok_or(RouteError::Overlapping { names: contested })?;
        names.iter().try_for_each(|name| require_provable(name))?;
        (names.is_empty() || current.loaded.orders_certificates()).ok_or(RouteError::ResolverAbsent)?;

        let files = Startup { directory: &self.directory, entry_points: &[], certificates: to_files, .. }.files();
        self.reassign(&current.ordered().filter(is_filed).collect(), &joining, files, within).await?;
        let (current, left) = (self.certificates().await?, to_resolver.iter().map(|(name, _)| *name).collect::<BTreeSet<_>>());
        self.install_certificates(current.changes(to_files.iter().copied(), |name| left.contains(&name)), within).await
    }

    pub async fn forget_certificates(&self, names: &BTreeSet<SubjectName>, within: Duration) -> Result<(), RouteError> { self.reassign(names, &[], BTreeMap::new(), within).await }

    async fn reassign(&self, leaving: &BTreeSet<SubjectName>, joining: &[&Certificate], files: BTreeMap<String, SecretSlice<u8>>, within: Duration) -> Result<(), RouteError> {
        self.cancel_orders(leaving.iter().filter_map(|name| if let SubjectName::Dns(host) = name { Some(host) } else { None })).await?;
        let account = self.account().await?;
        let mut resolvers = account.map(|account| decode::<BTreeMap<String, Account>>(account.expose_secret())).transpose()?.unwrap_or_default();
        let Account { certificates, contents } = resolvers.remove(Resolver::NAME).unwrap_or_default();
        let (left, kept): (Vec<_>, Vec<_>) = certificates.into_iter().flatten().partition(|certificate| !certificate.domain.names().is_disjoint(leaving));
        let held = kept.iter().map(|certificate| certificate.domain.names()).collect::<BTreeSet<_>>();
        let joined = joining.iter().filter(|certificate| !held.contains(&certificate.names)).map(|certificate| OrderedCertificate::from(*certificate)).collect::<Vec<_>>();
        if left.is_empty() && joined.is_empty() {
            return Ok(());
        }
        resolvers.extend([(Resolver::NAME.to_owned(), Account { certificates: Some(kept.into_iter().chain(joined).collect()), contents })]);
        let account = json!(resolvers).to_string().into_bytes().into();
        self.host.restart_with(&files.into_iter().chain([(self.account_path(), account)]).collect()).await?;
        self.answering(within).await.map(drop)
    }

    // --- [ORDERS]

    pub async fn account(&self) -> Result<Option<SecretSlice<u8>>, RouteError> {
        let account = self.host.read(&self.account_path()).await?.map(SecretSlice::from);
        Ok(account.filter(|account| !account.expose_secret().trim_ascii().is_empty()))
    }

    pub async fn import_account(&self, account: &SecretSlice<u8>) -> Result<(), RouteError> { self.host.restart_with(&BTreeMap::from([(self.account_path(), account.clone())])).await }

    fn account_path(&self) -> String { format!("{}/{}", self.directory, Resolver::STORAGE) }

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

    pub async fn cancel_order(&self, host: &Domain) -> Result<(), RouteError> { self.cancel_orders([host]).await }

    async fn cancel_orders<'hosts>(&self, hosts: impl IntoIterator<Item = &'hosts Domain>) -> Result<(), RouteError> {
        let files = hosts.into_iter().map(|host| (self.path(&order_file(host)), None)).collect::<BTreeMap<_, _>>();
        if files.is_empty() { Ok(()) } else { self.host.write(&files).await }
    }

    async fn order(&self, host: &Domain, loaded: &LoadedConfiguration, within: Duration) -> Result<ServedCertificate, RouteError> {
        loaded.orders_certificates().ok_or(RouteError::ResolverAbsent)?;
        require_provable(&host.clone().into())?;

        let (file, rule, answer) = (order_file(host), host_rule(host.as_ref()), format!("order/{host}"));
        let answering = json!({ "rule": format!(r#"{rule} && PathPrefix("/.well-known/acme-challenge/")"#), "priority": 1_u64 << 32, "service": "acme-http@internal" });
        let ordering = json!({ "entryPoints": [Administration::ENTRY_POINT], "rule": rule, "priority": 1, "service": "noop@internal", "tls": { "certResolver": Resolver::NAME } });
        let routing = |at: Option<Timestamp>| {
            let ordering = at.map(|at| (format!("{answer}/{}", at.as_nanosecond()), &ordering));
            let routers = iter::once((answer.clone(), &answering)).chain(ordering).collect::<BTreeMap<_, _>>();
            BTreeMap::from([(file.clone(), Some(File::new(&file, &Marker::Order(host.clone()), [("http", json!({ "routers": routers }))])))])
        };
        let (orders, answers) = (routing(Some(Timestamp::now())), routing(None));

        let errors = async || self.logged_errors("routerName", |router| router.strip_prefix(&answer).is_some_and(|stamp| stamp.starts_with('/'))).await;
        let earlier = errors().await;
        let started = Instant::now();
        let left = |until: Duration| until.saturating_sub(started.elapsed());
        let issuing = stream::iter(attempts(within)).then(async |until| {
            let ordered = self.load(&orders, left(within)).await;
            let answered = self.upload(&answers, left(within)).await;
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

fn require_provable(name: &SubjectName) -> Result<(), RouteError> {
    let is_provable = matches!(name, SubjectName::Dns(host) if !AsRef::<str>::as_ref(host).starts_with("*."));
    is_provable.ok_or_else(|| RouteError::Uncertified { host: name.to_string(), reasons: vec!["nobody can prove a wildcard or an address over HTTP".to_owned()] })
}

fn attempts(within: Duration) -> impl Iterator<Item = Duration> {
    const SHORTEST: Duration = Duration::from_secs(20);
    const LONGEST: Duration = Duration::from_mins(12);
    let ends = iter::successors(Some(SHORTEST), |end| Some((*end * 5).min(*end + LONGEST)));
    ends.take_while(move |end| *end + SHORTEST <= within).chain([within])
}

fn order_file(host: &Domain) -> String { format!("order-{}", hex::encode(Sha256::digest(host.to_string()))) }
