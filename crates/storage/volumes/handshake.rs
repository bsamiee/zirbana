use core::iter;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use futures::stream::{self, StreamExt, TryStreamExt};
use itertools::Itertools;
use nonempty_collections::nev;
use rustls_pki_types::pem::{self, PemObject};
use rustls_pki_types::{CertificateDer, UnixTime};
use secrecy::ExposeSecret;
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
    async fn read(root: &Machine) -> Result<Self, MachineError> { root.read(IDENTITIES).await?.map_or_else(|| Ok(Self::default()), |entries| root.decode("identities of `tlshd`", &entries)) }

    fn with(&self, role: Role, owners: &BTreeMap<Uuid, Option<Entry>>) -> Self {
        let others = self.0.iter().filter(|entry| entry.role != role || !owners.contains_key(&entry.owner));
        Self(others.chain(owners.values().flatten()).cloned().collect())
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

    async fn section(&self, root: &Machine, role: Role) -> Result<(String, [(PathBuf, Content); 2]), HandshakeError> {
        let [certificate, truststore] = [CERTIFICATE, TRUSTSTORE].map(|contents| role.path(contents));
        let identity = self.certificate(root, role)?.map(Certificate::to_pem);
        let identity = identity.map(|identity| (format!("x509.certificate={0}\nx509.private_key={0}\n", certificate.display()), Content::file(identity.expose_secret(), 0o600)));
        let trust = self.truststore(root, role).await?.map(|authorities| (format!("x509.truststore={}\n", truststore.display()), Content::file(authorities, 0o644)));
        let [(trust, authorities), (identity, key)] = [trust, identity].map(|file| file.unwrap_or_else(|| (String::new(), Content::Absent)));
        Ok((format!("[authenticate.{role}]\n{trust}{identity}"), [(certificate, key), (truststore, authorities)]))
    }

    async fn files(&self, root: &Machine) -> Result<Vec<(PathBuf, Content)>, HandshakeError> {
        let sections = stream::iter(Role::VARIANTS).then(|role| self.section(root, *role)).try_collect::<Vec<_>>().await?;
        let (settings, files) = sections.into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
        let entries = serde_json::to_vec(self).map_err(|source| root.failed("encode the identities of `tlshd`", Some(source.into())))?;
        let own = [(SETTINGS.into(), Content::file(settings.join("\n"), 0o644)), (IDENTITIES.into(), Content::file(entries, 0o600))];
        Ok(files.into_iter().flatten().chain(own).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUIREMENTS]

pub async fn obstacles(machine: &Machine) -> Result<Vec<Obstacle>, MachineError> {
    const KERNEL: &str = "grep -q ' tls_server_hello_x509$' /proc/kallsyms";
    const DISTRIBUTED: [&str; 2] = ["/etc/tlshd.conf", "/etc/tlshd/config"];
    let root = machine.root();
    let checks = [(SYSTEMD, Obstacle::Systemd), (PRIVILEGES, Obstacle::Privileges), (KERNEL, Obstacle::Handshake)];
    let (unmet, offer, settings) = tokio::join!(unmet(&root, checks), offered(&root, |_| PACKAGE), root.contents::<Vec<u8>>(DISTRIBUTED));
    let identity = settings?.into_iter().find(|(_, settings)| holds_identity(settings)).map(|(settings, _)| Obstacle::Identity { settings });
    Ok(unmet?.into_iter().chain(offer?.err()).chain(identity).collect())
}

fn holds_identity(settings: &[u8]) -> bool { String::from_utf8_lossy(settings).lines().any(|line| ["x509.", "keyrings"].iter().any(|key| line.trim_ascii_start().starts_with(key))) }

pub(crate) async fn public_authorities(machine: &Machine) -> Result<PathBuf, MachineError> {
    const BUNDLES: [&str; 2] = ["/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt"];
    machine.observe::<()>(BUNDLES).await?.into_keys().next().ok_or_else(|| machine.malformed("bundle of certificate authorities", None))
}

// --- [CHANGES]

pub async fn reconcile<'desired>(machine: &Machine, role: Role, owners: impl IntoIterator<Item = (Uuid, Option<&'desired Identity>)>, within: Duration) -> Result<(), HandshakeError> {
    let owners = owners.into_iter().map(|(owner, identity)| {
        let entry = identity.map(|Identity { certificate, authorities }| Entry { role, owner, certificate: Some(certificate.clone()), authorities: Some(authorities.clone()) });
        (owner, entry)
    });
    change(machine, role, owners.collect(), within).await
}

pub async fn trust(machine: &Machine, owner: Uuid, authorities: Option<&str>, within: Duration) -> Result<(), HandshakeError> {
    let role = Role::Client;
    let entry = Entry { role, owner, certificate: None, authorities: authorities.map(str::to_owned) };
    change(machine, role, [(owner, Some(entry))].into(), within).await
}

async fn change(machine: &Machine, role: Role, owners: BTreeMap<Uuid, Option<Entry>>, within: Duration) -> Result<(), HandshakeError> {
    let root = machine.root();
    owners.values().flatten().try_for_each(|entry| entry.anchors().map(drop))?;
    let changing = async {
        let former = Identities::read(&root).await?;
        let next = former.with(role, &owners);
        match (former.0.as_slice(), next.0.as_slice()) {
            _ if owners.is_empty() => Ok(()),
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
    root.while_locked(LOCK, changing).await?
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
    let files = identities.files(root).await?;
    let (daemon, units) = (UnitName::new(DAEMON, UnitType::Service), Units::connect(root, Scope::System).await?);
    if !root.are_placed(files.iter().filter(|(path, _)| path == Path::new(SETTINGS))).await? {
        units.stop([&daemon]).await?;
    }
    let command = nev![DAEMON.to_owned(), "--config".to_owned(), SETTINGS.to_owned()];
    units.install([&DropIn { name: env!("CARGO_PKG_NAME").to_owned(), unit: daemon.clone(), exec_start: Some(command.into()), .. }]).await?;
    root.place(files).await?;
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
    units.install([&DropIn { name: env!("CARGO_PKG_NAME").to_owned(), unit: daemon, .. }]).await?;
    let files = Role::VARIANTS.iter().flat_map(|role| [CERTIFICATE, TRUSTSTORE].map(|contents| role.path(contents)));
    root.place(files.chain([SETTINGS, IDENTITIES].map(PathBuf::from)).map(|path| (path, Content::Absent))).await?;
    Ok(())
}

// --- [OBSERVATION]

pub(crate) async fn is_current(root: &Machine, role: Role, owner: Uuid) -> Result<bool, HandshakeError> {
    let identities = Identities::read(root).await?;
    if !identities.of(role).any(|entry| entry.owner == owner) {
        return Ok(false);
    }
    let (files, units) = (identities.files(root).await?, Units::connect(root, Scope::System).await?);
    Ok(units.status(&UnitName::new(DAEMON, UnitType::Service)).await?.is_active() && root.are_placed(&files).await?)
}
