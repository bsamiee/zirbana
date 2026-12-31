use core::{num::NonZero, time::Duration};
use std::io::{self, ErrorKind};
use std::{borrow::Cow, path::Path};

use fs_err::File;
use itertools::{Itertools, chain};
use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use url::Url;
#[cfg(feature = "accounts")]
use zirbana_accounts::{
    Login, Provider, ProviderError, Refusal,
    object_store::{self, Bucket},
};

use crate::errors::PostgresError;

// --- [MODULES] -------------------------------------------------------------------------

mod archive;
mod intervals;
mod reading;
mod targets;

// --- [VALUES] --------------------------------------------------------------------------

const CONFIGURATION: &str = "/etc/pgbackrest/pgbackrest.conf";

const AUTHORITY: &str = "/etc/pgbackrest/authority.pem";

const SERVICE_ACCOUNT: &str = "/etc/pgbackrest/service-account.json";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ARCHIVING]

#[derive(Debug, Clone)]
pub struct Archiving {
    pub stanza: Stanza,
    pub repository: Repository,
    pub policy: Policy,
    pub processes: NonZero<u16> = const { NonZero::new(4).unwrap() },
}

impl Archiving {
    #[cfg(feature = "docker")]
    pub(crate) const FILES: [&str; 3] = [CONFIGURATION, AUTHORITY, SERVICE_ACCOUNT];

    pub fn settings(&self) -> [(&'static str, String); 3] {
        [
            ("archive_mode", "on".to_owned()),
            ("archive_command", format!("pgbackrest --stanza={} archive-push %p", self.stanza)),
            ("archive_timeout", format!("{}s", self.policy.segment_timeout().as_secs())),
        ]
    }

    pub fn restore_command(&self) -> String { format!("pgbackrest --stanza={} archive-get %f \"%p\" || exit $(($? == 1 ? 1 : 255))", self.stanza) }

    pub fn files(&self, data_directory: &str) -> Result<[(&'static str, SecretString); 3], PostgresError> {
        let Self { stanza, repository, policy, processes } = self;
        let Repository { service, path, authority, passphrase, .. } = repository;
        let (processes, days) = (processes.to_string(), (policy.retention().as_secs() / Policy::DAY.as_secs()).to_string());
        let general = [
            ("archive-async", "y"),
            ("compress-type", "zst"),
            ("expire-auto", "n"),
            ("log-level-console", "off"),
            ("log-level-file", "off"),
            ("log-level-stderr", "warn"),
            ("process-max", processes.as_str()),
            ("spool-path", "/tmp/pgbackrest-spool"),
            ("start-fast", "y"),
        ];
        let options = chain!(
            repository.store_options()?,
            [("path", format!("/{}", path.trim_matches('/')).into())],
            authority.iter().map(|_| ("storage-ca-file", AUTHORITY.into())),
            passphrase.iter().flat_map(|passphrase| [("cipher-type", "aes-256-cbc".into()), ("cipher-pass", passphrase.expose_secret().into())]),
            [("bundle", "y"), ("block", "y"), ("retention-full-type", "time"), ("retention-full", days.as_str()), ("retention-history", days.as_str())].map(|(name, value)| (name, value.into())),
        )
        .collect_vec();
        let is_unusable = |value: &str| value.is_empty() || value.trim() != value || value.contains(char::is_control);
        PostgresError::unless("archive repository", options.iter().filter(|(_, value)| is_unusable(value)).map(|(name, _)| format!("has no usable `{name}`")))?;
        let configuration = format!(
            "[global]\n{}{}\n[{stanza}]\npg1-path={data_directory}\n",
            general.iter().format_with("", |(name, value), line| line(&format_args!("{name}={value}\n"))),
            options.iter().format_with("", |(name, value), line| line(&format_args!("repo1-{name}={value}\n"))),
        );
        let service_account = if let Service::Google { service_account: Some(key) } = service { key.clone() } else { String::new().into() };
        Ok([(CONFIGURATION, configuration.into()), (AUTHORITY, authority.clone().unwrap_or_default().into()), (SERVICE_ACCOUNT, service_account)])
    }

    pub fn admit(&self, lock: &impl StanzaLock) -> Result<(), PostgresError> {
        let is_covered = *lock.stanza() == self.stanza;
        is_covered.ok_or_else(|| PostgresError::refused(format_args!("stanza `{}`", self.stanza), format_args!("cannot change under a lock of stanza `{}`", lock.stanza())))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(try_from = "String")]
pub struct Stanza(String);

impl TryFrom<String> for Stanza {
    type Error = PostgresError;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        let is_plain = name.starts_with(|first: char| first.is_ascii_alphanumeric()) && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'));
        (is_plain && name != "global").ok_or_else(|| PostgresError::refused(format_args!("stanza `{name}`"), "needs a name of letters, digits, `-`, `.` and `_` other than `global`"))?;
        Ok(Self(name))
    }
}

pub trait StanzaLock {
    fn stanza(&self) -> &Stanza;
}

#[derive(Debug)]
pub struct LocalLock {
    stanza: Stanza,
    file: File,
}

impl LocalLock {
    pub fn acquire(folder: &Path, stanza: Stanza) -> io::Result<Self> {
        let file = File::create(folder.join(format!("{stanza}.lock")))?;
        file.try_lock()?;
        Ok(Self { stanza, file })
    }

    pub fn release(self) -> io::Result<()> { self.file.unlock() }
}

impl StanzaLock for LocalLock {
    fn stanza(&self) -> &Stanza { &self.stanza }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub objective: Duration = Duration::from_mins(5),
    pub every: Duration = Duration::from_hours(24),
    pub full: Duration = Duration::from_hours(7 * 24),
    pub keep: Duration,
}

impl Policy {
    const DAY: Duration = Duration::from_hours(24);

    fn segment_timeout(&self) -> Duration { (self.objective / 2).clamp(Duration::from_secs(1), Duration::from_secs(1_073_741_823)) }

    fn retention(&self) -> Duration { Self::DAY.saturating_mul(u32::try_from(self.keep.as_secs().div_ceil(Self::DAY.as_secs())).unwrap_or(u32::MAX).clamp(1, 9_999_999)) }

    pub fn next_backup(&self, backups: &[BaseBackup], now: Timestamp) -> Option<BackupKind> {
        let elapsed = |backup: &BaseBackup| Duration::try_from(now.duration_since(backup.started)).unwrap_or_default();
        let mut usable = backups.iter().filter(|backup| !backup.is_damaged);
        let full = usable.clone().rfind(|backup| backup.kind == BackupKind::Full).map(elapsed);
        let is_due = usable.next_back().is_none_or(|newest| elapsed(newest) + self.every / 8 >= self.every);
        is_due.then_some(if full.is_some_and(|elapsed| elapsed + self.every / 2 < self.full) { BackupKind::Incremental } else { BackupKind::Full })
    }
}

// --- [REPOSITORY]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Repository<Secret = SecretString> {
    pub endpoint: Url,
    pub bucket: String,
    pub service: Service<Secret>,
    pub path: String,
    pub authority: Option<String>,
    pub passphrase: Option<Secret>,
}

impl<Secret> Repository<Secret> {
    pub fn try_map<Resolved, E>(self, mut resolve: impl FnMut(Secret) -> Result<Resolved, E>) -> Result<Repository<Resolved>, E> {
        let Self { endpoint, bucket, service, path, authority, passphrase } = self;
        let service = match service {
            Service::S3 { region, uri_style, key } => {
                let key = key.map(|AccessKey { id, secret, token }| Ok::<_, E>(AccessKey { id: resolve(id)?, secret: resolve(secret)?, token: token.map(&mut resolve).transpose()? }));
                Service::S3 { region, uri_style, key: key.transpose()? }
            }
            Service::Google { service_account } => Service::Google { service_account: service_account.map(&mut resolve).transpose()? },
            Service::Azure { account, key } => Service::Azure { account, key: key.map(|AzureKey { kind, secret }| resolve(secret).map(|secret| AzureKey { kind, secret })).transpose()? },
        };
        Ok(Repository { endpoint, bucket, service, path, authority, passphrase: passphrase.map(resolve).transpose()? })
    }
}

impl Repository {
    fn store_options(&self) -> Result<Vec<(&'static str, Cow<'_, str>)>, PostgresError> {
        let (address, bucket) = (origin(&self.endpoint)?, Cow::from(&self.bucket));
        Ok(match &self.service {
            Service::S3 { region, uri_style, key } => chain!(
                [("type", "s3".into()), ("s3-endpoint", address.into()), ("s3-region", region.into()), ("s3-bucket", bucket), ("s3-uri-style", uri_style.to_string().into())],
                [("s3-key-type", key.as_ref().map_or("auto", |_| "shared").into())],
                key.iter().flat_map(|AccessKey { id, secret, token }| chain!([("s3-key", id), ("s3-key-secret", secret)], token.iter().map(|token| ("s3-token", token)))).map(exposed),
            )
            .collect(),
            Service::Google { service_account } => chain!(
                [("type", "gcs".into()), ("gcs-endpoint", address.into()), ("gcs-bucket", bucket), ("gcs-key-type", service_account.as_ref().map_or("auto", |_| "service").into())],
                service_account.iter().map(|_| ("gcs-key", SERVICE_ACCOUNT.into())),
            )
            .collect(),
            Service::Azure { account, key } => {
                let (endpoint, uri_style) = match address.split_once(&format!("//{account}.")) {
                    Some((scheme, service)) => (format!("{scheme}//{service}"), UriStyle::Host),
                    None => (address, UriStyle::Path),
                };
                chain!(
                    [("type", "azure".into()), ("azure-endpoint", endpoint.into()), ("azure-account", account.into()), ("azure-container", bucket), ("azure-uri-style", uri_style.to_string().into())],
                    [("azure-key-type", key.as_ref().map_or_else(|| "auto".into(), |key| key.kind.to_string().into()))],
                    key.iter().map(|key| ("azure-key", &key.secret)).map(exposed),
                )
                .collect()
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Service<Secret = SecretString> {
    S3 { region: String, uri_style: UriStyle, key: Option<AccessKey<Secret>> },
    Google { service_account: Option<Secret> },
    Azure { account: String, key: Option<AzureKey<Secret>> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum UriStyle {
    Host,
    Path,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessKey<Secret = SecretString> {
    pub id: Secret,
    pub secret: Secret,
    pub token: Option<Secret>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AzureKey<Secret = SecretString> {
    pub kind: AzureKeyKind,
    pub secret: Secret,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum AzureKeyKind {
    #[display("shared")]
    Shared,
    #[display("sas")]
    SharedAccessSignature,
}

#[cfg(feature = "accounts")]
impl Repository {
    pub fn in_bucket(bucket: &Bucket, path: String) -> Result<Self, ProviderError> {
        let Bucket { name, provider, .. } = bucket;
        let endpoint = Url::parse(&bucket.endpoint).map_err(ProviderError::sdk(*provider, "address the bucket"))?;
        let uri_style = if *provider == Provider::Aws && !name.contains('.') { UriStyle::Host } else { UriStyle::Path };
        let service = match (&bucket.service, bucket.login.clone().map_err(|refusal| provider.refuse(name, refusal))?) {
            (object_store::Service::S3 { region, .. }, Login::AccessKey { id, secret }) =>
                Service::S3 { region: region.clone(), uri_style, key: Some(AccessKey { id: id.into(), secret, token: None }) },
            (object_store::Service::S3 { region, .. }, Login::Machine) => Service::S3 { region: region.clone(), uri_style, key: None },
            (object_store::Service::Azure { account, .. }, Login::Machine) => Service::Azure { account: account.clone(), key: None },
            (object_store::Service::Google(_), Login::ServiceAccount(key)) => Service::Google { service_account: Some(key) },
            (object_store::Service::Google(_), Login::Machine) => Service::Google { service_account: None },
            _ => return Err(provider.refuse(name, Refusal::Unsupported("pgBackRest signs in there in another way"))),
        };
        Ok(Self { endpoint, bucket: name.clone(), service, path, authority: None, passphrase: None })
    }
}

// --- [FAILURES]

#[derive(Debug, thiserror::Error)]
#[error("pgBackRest could not finish `{command}` for stanza `{stanza}`: {fault}")]
pub struct ArchiveError {
    pub stanza: Stanza,
    pub command: &'static str,
    pub fault: Fault,
    pub source: Diagnostic,
}

impl ArchiveError {
    pub fn new(stanza: &Stanza, command: &'static str, code: Option<u32>, output: String) -> Self {
        Self { stanza: stanza.clone(), command, fault: Fault::reported(code, &output), source: Diagnostic(output) }
    }

    pub fn damaged(stanza: &Stanza, command: &'static str, report: String) -> Self { Self { stanza: stanza.clone(), command, fault: Fault::Damaged, source: Diagnostic(report) } }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Diagnostic(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[non_exhaustive]
pub enum Fault {
    #[display("another process of pgBackRest works on it")]
    Locked,
    #[display("its store does not answer")]
    StoreUnreachable,
    #[display("its store refuses the request")]
    StoreRefused,
    #[display("no server that writes answers")]
    WriterUnreachable,
    #[display("WAL did not arrive in time")]
    WalDelayed,
    #[display("another segment has the name of this one")]
    WalDiverged,
    #[display("it belongs to another cluster")]
    OtherCluster,
    #[display("no base backup leads to the target")]
    NoBaseBackup,
    #[display("what it read is damaged, or encrypted with another passphrase")]
    Damaged,
    #[display("its output states the reason")]
    Other,
}

impl Fault {
    const ERRORS: [(u32, &str, Self); 16] = [
        (26, "ChecksumError", Self::Damaged),
        (28, "FileInvalidError", Self::Damaged),
        (29, "FormatError", Self::Damaged),
        (39, "ProtocolError", Self::StoreRefused),
        (44, "ArchiveMismatchError", Self::OtherCluster),
        (45, "ArchiveDuplicateError", Self::WalDiverged),
        (49, "HostConnectError", Self::StoreUnreachable),
        (50, "LockAcquireError", Self::Locked),
        (51, "BackupMismatchError", Self::OtherCluster),
        (56, "DbConnectError", Self::WriterUnreachable),
        (58, "DbMismatchError", Self::OtherCluster),
        (75, "BackupSetInvalidError", Self::NoBaseBackup),
        (82, "ArchiveTimeoutError", Self::WalDelayed),
        (95, "CryptoError", Self::Damaged),
        (101, "ServiceError", Self::StoreUnreachable),
        (105, "AccessError", Self::StoreRefused),
    ];

    fn reported(code: Option<u32>, output: &str) -> Self {
        let find = |is_reported: &dyn Fn(u32, &str) -> bool| Self::ERRORS.into_iter().find(|&(code, name, _)| is_reported(code, name));
        let mut bracketed = output.split('[').skip(1).filter_map(|rest| Some(rest.split_once(']')?.0));
        let error = find(&|known, _| Some(known) == code).or_else(|| bracketed.find_map(|word| find(&|known, name| word == name || word.parse() == Ok(known))));
        error.map_or(Self::Other, |(.., fault)| fault)
    }
}

impl From<Fault> for ErrorKind {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Locked | Fault::WalDelayed => Self::ResourceBusy,
            Fault::StoreUnreachable | Fault::WriterUnreachable => Self::HostUnreachable,
            Fault::StoreRefused => Self::PermissionDenied,
            Fault::WalDiverged | Fault::OtherCluster | Fault::NoBaseBackup | Fault::Damaged | Fault::Other => Self::InvalidInput,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn exposed<'secret>((name, secret): (&'static str, &'secret SecretString)) -> (&'static str, Cow<'secret, str>) { (name, secret.expose_secret().into()) }

fn origin(endpoint: &Url) -> Result<String, PostgresError> {
    let origin = endpoint.origin().ascii_serialization();
    let is_server = matches!(endpoint.scheme(), "http" | "https") && origin.parse::<Url>().is_ok_and(|server| server == *endpoint);
    is_server.ok_or_else(|| PostgresError::refused("archive repository", format_args!("cannot use `{endpoint}`, as pgBackRest reaches a server by scheme, host and port alone")))?;
    Ok(origin)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::archive::{Archive, BackupKind, BaseBackup, Cluster, InvalidSegment, Problem, Segment, Timeline, Writer};
pub use self::intervals::Interval;
pub use self::reading::Reader;
pub use self::targets::{Recovery, Target, Unrecoverable, Window};
