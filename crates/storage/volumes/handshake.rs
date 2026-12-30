use core::time::Duration;
use core::{fmt, iter};
use std::path::{Path, PathBuf};

use futures::stream::{self, StreamExt, TryStreamExt};
use itertools::Itertools;
use nonempty_collections::nev;
use rustls_pki_types::pem::{self, PemObject};
use rustls_pki_types::{CertificateDer, UnixTime};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use strum::VariantArray;
use uuid::Uuid;
use webpki::{ALL_VERIFICATION_ALGS, EndEntityCert, KeyUsage, anchor_from_trusted_cert};
use zirbana_certificates::Certificate;
use zirbana_machine::commands::shell;
use zirbana_machine::files::Content;
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::units::{DropIn, UnitName, UnitType, Units};

use crate::errors::HandshakeError;
use crate::obstacles::{Obstacle, PRIVILEGES, SYSTEMD, offered, unmet};

// --- [VALUES] --------------------------------------------------------------------------

const DAEMON: &str = "tlshd";
const PACKAGE: &str = "ktls-utils";

const SETTINGS: &str = concat!("/etc/tlshd/", env!("CARGO_PKG_NAME"), "/config");
const IDENTITIES: &str = concat!("/etc/tlshd/", env!("CARGO_PKG_NAME"), "/identities.json");

const CERTIFICATE: &str = "certificate";
const TRUSTSTORE: &str = "authorities";

const LOCK: &str = concat!("/run/lock/", env!("CARGO_PKG_NAME"), "-handshake.lock");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Identity {
    pub certificate: Certificate,
    pub authorities: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, strum::VariantArray)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Role {
    Client,
    Server,
}

impl Role {
    fn path(self, contents: &str) -> PathBuf { Path::new(SETTINGS).with_file_name(format!("{self}-{contents}.pem")) }

    fn accepts(self, certificate: &Certificate, authorities: &[CertificateDer<'_>]) -> bool {
        let usage = match self {
            Self::Client => KeyUsage::client_auth(),
            Self::Server => KeyUsage::server_auth(),
        };
        let anchors = authorities.iter().filter_map(|authority| anchor_from_trusted_cert(authority).ok()).collect::<Vec<_>>();
        let intermediates = CertificateDer::pem_slice_iter(certificate.chain.as_bytes()).flatten().skip(1).collect::<Vec<_>>();
        let end = Duration::from_secs(certificate.validity.end().as_second().try_into().unwrap_or_default());
        let leaf = EndEntityCert::try_from(&certificate.leaf);
        leaf.is_ok_and(|leaf| leaf.verify_for_usage(ALL_VERIFICATION_ALGS, &anchors, &intermediates, UnixTime::since_unix_epoch(end), usage, None, None).is_ok())
    }
}

// --- [IDENTITIES]

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    role: Role,
    owner: Uuid,
    certificate: Option<Certificate>,
    authorities: Option<String>,
}

impl Entry {
    fn anchors(&self) -> Result<Vec<CertificateDer<'static>>, pem::Error> {
        self.authorities.as_deref().map_or(Ok(Vec::new()), |authorities| {
            let anchors = CertificateDer::pem_slice_iter(authorities.as_bytes()).collect::<Result<Vec<_>, _>>()?;
            Some(anchors).filter(|anchors| !anchors.is_empty()).ok_or(pem::Error::NoItemsFound)
        })
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Identities(Vec<Entry>);

impl Identities {
    async fn read(root: &Machine) -> Result<Self, MachineError> {
        root.read(Path::new(IDENTITIES)).await?.map_or_else(|| Ok(Self::default()), |entries| root.decode("identities of `tlshd`", &entries))
    }

    fn with(&self, role: Role, owner: Uuid, entry: Option<Entry>) -> Self {
        let others = self.0.iter().filter(|entry| (entry.role, entry.owner) != (role, owner)).cloned();
        Self(others.chain(entry).collect())
    }

    fn of(&self, role: Role) -> impl Iterator<Item = &Entry> { self.0.iter().filter(move |entry| entry.role == role) }

    fn certificate(&self, root: &Machine, role: Role) -> Result<Option<&Certificate>, HandshakeError> {
        let certified = self.of(role).filter_map(|entry| Some((entry, entry.certificate.as_ref()?)));
        let certified = certified.map(|(entry, certificate)| Ok((entry.owner, certificate, entry.anchors()?))).collect::<Result<Vec<_>, pem::Error>>()?;
        let is_common = |(owner, certificate, _): &&(Uuid, &Certificate, Vec<CertificateDer<'_>>)| {
            certified.iter().filter(|(other, ..)| other != owner).all(|(.., authorities)| role.accepts(certificate, authorities))
        };
        match certified.iter().filter(is_common).max_by_key(|(_, certificate, _)| *certificate.validity.end()) {
            None if !certified.is_empty() => Err(HandshakeError::Authorities { host: root.host().into_owned(), role, owners: certified.iter().map(|(owner, ..)| *owner).collect() }),
            common => Ok(common.map(|(_, certificate, _)| *certificate)),
        }
    }

    async fn truststore(&self, root: &Machine, role: Role) -> Result<Option<String>, MachineError> {
        let stated = self.of(role).filter_map(|entry| entry.authorities.as_deref()).unique().collect::<Vec<_>>();
        match self.of(role).find(|entry| entry.authorities.is_none()) {
            _ if stated.is_empty() => Ok(None),
            None => Ok(Some(stated.join("\n"))),
            Some(_) => {
                let public = root.read(&public_authorities(root).await?).await?.unwrap_or_default();
                Ok(Some(iter::chain(stated, [&*String::from_utf8_lossy(&public)]).join("\n")))
            }
        }
    }

    async fn section(&self, root: &Machine, role: Role) -> Result<Section, HandshakeError> {
        Ok(Section { role, certificate: self.certificate(root, role)?.map(Certificate::to_pem), truststore: self.truststore(root, role).await? })
    }
}

// --- [SETTINGS]

struct Section {
    role: Role,
    certificate: Option<SecretString>,
    truststore: Option<String>,
}

impl Section {
    fn files(&self) -> [(PathBuf, Content); 2] {
        let certificate = self.certificate.as_ref().map_or(Content::Absent, |certificate| Content::file(certificate.expose_secret(), 0o600));
        let truststore = self.truststore.as_deref().map_or(Content::Absent, |truststore| Content::file(truststore, 0o644));
        [(self.role.path(CERTIFICATE), certificate), (self.role.path(TRUSTSTORE), truststore)]
    }
}

impl fmt::Display for Section {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(formatter, "[authenticate.{}]", self.role)?;
        self.truststore.iter().try_for_each(|_| writeln!(formatter, "x509.truststore={}", self.role.path(TRUSTSTORE).display()))?;
        self.certificate.iter().try_for_each(|_| writeln!(formatter, "x509.certificate={0}\nx509.private_key={0}", self.role.path(CERTIFICATE).display()))
    }
}

struct Configuration {
    settings: (PathBuf, Content),
    files: Vec<(PathBuf, Content)>,
}

impl Configuration {
    async fn new(root: &Machine, identities: &Identities) -> Result<Self, HandshakeError> {
        let sections = stream::iter(Role::VARIANTS).then(|role| identities.section(root, *role)).try_collect::<Vec<_>>().await?;
        let entries = serde_json::to_vec(identities).map_err(|source| root.failed("encode the identities of `tlshd`", Some(source.into())))?;
        Ok(Self {
            settings: (SETTINGS.into(), Content::file(sections.iter().join("\n"), 0o644)),
            files: sections.iter().flat_map(Section::files).chain([(IDENTITIES.into(), Content::file(entries, 0o600))]).collect(),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUIREMENTS]

pub async fn obstacles(machine: &Machine) -> Result<Vec<Obstacle>, MachineError> {
    const KERNEL: &str = "grep -q ' tls_server_hello_x509$' /proc/kallsyms";
    const DISTRIBUTED: [&str; 2] = ["/etc/tlshd.conf", "/etc/tlshd/config"];
    let root = machine.root();
    let checks = [(SYSTEMD, Obstacle::Systemd), (PRIVILEGES, Obstacle::Privileges), (KERNEL, Obstacle::Handshake)];
    let (unmet, offer, settings) = tokio::join!(unmet(&root, checks), offered(&root, |_| PACKAGE), root.contents::<Vec<u8>>(DISTRIBUTED.map(Path::new)));
    let identity = settings?.into_iter().find(|(_, settings)| holds_identity(settings)).map(|(settings, _)| Obstacle::Identity { settings });
    Ok(unmet?.into_iter().chain(offer?.err()).chain(identity).collect())
}

fn holds_identity(settings: &[u8]) -> bool { String::from_utf8_lossy(settings).lines().any(|line| ["x509.", "keyrings"].iter().any(|key| line.trim_ascii_start().starts_with(key))) }

pub(crate) async fn public_authorities(machine: &Machine) -> Result<PathBuf, MachineError> {
    const BUNDLES: [&str; 2] = ["/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt"];
    machine.observe::<()>(BUNDLES.map(Path::new)).await?.into_keys().next().ok_or_else(|| machine.malformed("bundle of certificate authorities", None))
}

// --- [CHANGES]

pub async fn reconcile(machine: &Machine, role: Role, owner: Uuid, identity: Option<&Identity>, within: Duration) -> Result<(), HandshakeError> {
    let entry = identity.map(|Identity { certificate, authorities }| Entry { role, owner, certificate: Some(certificate.clone()), authorities: Some(authorities.clone()) });
    change(machine, role, owner, entry, within).await
}

pub async fn trust(machine: &Machine, owner: Uuid, authorities: Option<&str>, within: Duration) -> Result<(), HandshakeError> {
    let role = Role::Client;
    change(machine, role, owner, Some(Entry { role, owner, certificate: None, authorities: authorities.map(str::to_owned) }), within).await
}

async fn change(machine: &Machine, role: Role, owner: Uuid, entry: Option<Entry>, within: Duration) -> Result<(), HandshakeError> {
    let root = machine.root();
    entry.as_ref().map(Entry::anchors).transpose()?;
    let changing = async {
        let former = Identities::read(&root).await?;
        let next = former.with(role, owner, entry);
        match (former.0.as_slice(), next.0.as_slice()) {
            ([], []) => Ok(()),
            ([_, ..], []) => withdraw(&root).await,
            ([_, ..], [_, ..]) => install(&root, &next, within).await,
            ([], [_, ..]) => {
                let obstacles = obstacles(&root).await?;
                obstacles.is_empty().ok_or_else(|| HandshakeError::Obstacles { host: root.host().into_owned(), obstacles })?;
                install(&root, &next, within).await
            }
        }
    };
    root.while_locked(Path::new(LOCK), changing, HandshakeError::from).await
}

async fn install(root: &Machine, identities: &Identities, within: Duration) -> Result<(), HandshakeError> {
    const LISTENS: &str = r#"
        listens() {
            pid=$(systemctl show --property=MainPID --value -- "$1") && read -r _ _ state _ <"/proc/$pid/stat" && test "$state" = S || return
            sockets=$(readlink "/proc/$pid/fd/"* | sed -n 's/^socket:\[\(.*\)\]$/\1/p') && test -n "$sockets" || return
            while read -r _ protocol _ _ _ _ _ _ _ socket _; do test "$protocol" != 16 || printf '%s\n' "$socket"; done </proc/net/netlink | grep -qxF -- "$sockets"
        }
        for _ in $(seq 200); do
            listens "$1" 2>/dev/null && exit
            sleep 0.05
        done
        echo "$1 runs and does not listen for handshakes of the kernel" >&2
        exit 1"#;
    let Configuration { settings, files } = Configuration::new(root, identities).await?;
    let (daemon, units) = (UnitName::new(DAEMON, UnitType::Service), Units::connect(root, Scope::System).await?);
    if !are_placed(root, [&settings]).await? {
        units.stop([&daemon]).await?;
    }
    let command = nev![DAEMON.to_owned(), "--config".to_owned(), SETTINGS.to_owned()];
    units.override_units(env!("CARGO_PKG_NAME"), &[DropIn { unit: daemon.clone(), exec_start: Some(command.into()), .. }]).await?;
    root.place(files.into_iter().chain([settings])).await?;
    root.ensure_packages(&[PACKAGE], within).await?;
    units.enable([&daemon]).await?;
    units.start([&daemon]).await?;
    root.exec(shell(LISTENS).args([DAEMON])).await?;
    Ok(())
}

async fn withdraw(root: &Machine) -> Result<(), HandshakeError> {
    let (daemon, units) = (UnitName::new(DAEMON, UnitType::Service), Units::connect(root, Scope::System).await?);
    units.disable([&daemon]).await?;
    units.stop([&daemon]).await?;
    units.override_units(env!("CARGO_PKG_NAME"), &[DropIn { unit: daemon, .. }]).await?;
    let files = Role::VARIANTS.iter().flat_map(|role| [CERTIFICATE, TRUSTSTORE].map(|contents| role.path(contents)));
    root.place(files.chain([SETTINGS, IDENTITIES].map(PathBuf::from)).map(|path| (path, Content::Absent))).await?;
    Ok(())
}

// --- [OBSERVATION]

pub(crate) async fn is_current(root: &Machine, role: Role, owner: Uuid) -> Result<bool, HandshakeError> {
    let identities = Identities::read(root).await?;
    match identities.of(role).find(|entry| entry.owner == owner) {
        None => Ok(false),
        Some(_) => {
            let Configuration { settings, files } = Configuration::new(root, &identities).await?;
            let units = Units::connect(root, Scope::System).await?;
            Ok(units.status(&UnitName::new(DAEMON, UnitType::Service)).await?.is_active() && are_placed(root, iter::chain([&settings], &files)).await?)
        }
    }
}

pub(crate) async fn are_placed(root: &Machine, files: impl IntoIterator<Item = &(PathBuf, Content)>) -> Result<bool, MachineError> {
    let files = files.into_iter().collect::<Vec<_>>();
    let nodes = root.observe::<[u8; 32]>(files.iter().map(|(path, _)| path.as_path())).await?;
    Ok(files.iter().all(|(path, content)| nodes.get(path).map_or(matches!(content, Content::Absent), |node| node.matches(content))))
}
