use core::{num::NonZero, time::Duration};
use std::{borrow::Cow, io, path::Path};

use fs_err::File;
use itertools::{Itertools, chain};
use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use url::Url;
#[cfg(feature = "accounts")]
use zirbana_accounts::{
    Login, Provider, ProviderError, Refusal,
    object_store::{Bucket, Service},
};

use crate::errors::{Cause, PostgresError};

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
        let Self { stanza, repository: Repository { store, path, authority, passphrase }, policy, processes } = self;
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
        let repository = chain!(
            store.options()?,
            [("path", format!("/{}", path.trim_matches('/')).into())],
            authority.iter().map(|_| ("storage-ca-file", AUTHORITY.into())),
            passphrase.iter().flat_map(|passphrase| [("cipher-type", "aes-256-cbc".into()), ("cipher-pass", passphrase.expose_secret().into())]),
            [("bundle", "y"), ("block", "y"), ("retention-full-type", "time"), ("retention-full", days.as_str()), ("retention-history", days.as_str())].map(|(name, value)| (name, value.into())),
        )
        .collect_vec();
        let is_unusable = |value: &str| value.is_empty() || value.trim() != value || value.contains(char::is_control);
        PostgresError::unless("archive repository", repository.iter().filter(|(_, value)| is_unusable(value)).map(|(name, _)| format!("has no usable `{name}`")))?;
        let configuration = format!(
            "[global]\n{}{}\n[{stanza}]\npg1-path={data_directory}\n",
            general.iter().format_with("", |(name, value), line| line(&format_args!("{name}={value}\n"))),
            repository.iter().format_with("", |(name, value), line| line(&format_args!("repo1-{name}={value}\n"))),
        );
        let service_account = match store {
            Store::Google { login: GoogleLogin::ServiceAccount(key), .. } => key.clone(),
            Store::Google { login: GoogleLogin::Instance, .. } | Store::S3 { .. } | Store::Azure { .. } => String::new().into(),
        };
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
    pub store: Store<Secret>,
    pub path: String,
    pub authority: Option<String>,
    pub passphrase: Option<Secret>,
}

impl<Secret> Repository<Secret> {
    pub fn try_map<Resolved, E>(self, mut resolve: impl FnMut(Secret) -> Result<Resolved, E>) -> Result<Repository<Resolved>, E> {
        let Self { store, path, authority, passphrase } = self;
        Ok(Repository { store: store.try_map(&mut resolve)?, path, authority, passphrase: passphrase.map(resolve).transpose()? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Store<Secret = SecretString> {
    S3 { endpoint: Url, region: String, bucket: String, uri_style: UriStyle, login: S3Login<Secret> },
    Google { endpoint: Url, bucket: String, login: GoogleLogin<Secret> },
    Azure { endpoint: Url, account: String, container: String, login: AzureLogin<Secret> },
}

impl<Secret> Store<Secret> {
    fn try_map<Resolved, E>(self, resolve: &mut impl FnMut(Secret) -> Result<Resolved, E>) -> Result<Store<Resolved>, E> {
        Ok(match self {
            Self::S3 { endpoint, region, bucket, uri_style, login } => Store::S3 {
                endpoint,
                region,
                bucket,
                uri_style,
                login: match login {
                    S3Login::AccessKey { id, secret, token } => S3Login::AccessKey { id: resolve(id)?, secret: resolve(secret)?, token: token.map(resolve).transpose()? },
                    S3Login::InstanceRole => S3Login::InstanceRole,
                },
            },
            Self::Google { endpoint, bucket, login } => Store::Google {
                endpoint,
                bucket,
                login: match login {
                    GoogleLogin::ServiceAccount(key) => GoogleLogin::ServiceAccount(resolve(key)?),
                    GoogleLogin::Instance => GoogleLogin::Instance,
                },
            },
            Self::Azure { endpoint, account, container, login } => Store::Azure {
                endpoint,
                account,
                container,
                login: match login {
                    AzureLogin::SharedKey(key) => AzureLogin::SharedKey(resolve(key)?),
                    AzureLogin::SharedAccessSignature(signature) => AzureLogin::SharedAccessSignature(resolve(signature)?),
                    AzureLogin::ManagedIdentity => AzureLogin::ManagedIdentity,
                },
            },
        })
    }
}

impl Store {
    fn options(&self) -> Result<Vec<(&'static str, Cow<'_, str>)>, PostgresError> {
        let (location, login) = match self {
            Self::S3 { endpoint, region, bucket, uri_style, login } => (
                vec![("type", "s3".into()), ("s3-endpoint", origin(endpoint)?.into()), ("s3-region", region.into()), ("s3-bucket", bucket.into()), ("s3-uri-style", uri_style.to_string().into())],
                match login {
                    S3Login::AccessKey { id, secret, token } => chain!(
                        [("s3-key-type", "shared".into()), ("s3-key", id.expose_secret().into()), ("s3-key-secret", secret.expose_secret().into())],
                        token.iter().map(|token| ("s3-token", token.expose_secret().into())),
                    )
                    .collect(),
                    S3Login::InstanceRole => vec![("s3-key-type", "auto".into())],
                },
            ),
            Self::Google { endpoint, bucket, login } => (vec![("type", "gcs".into()), ("gcs-endpoint", origin(endpoint)?.into()), ("gcs-bucket", bucket.into())], match login {
                GoogleLogin::ServiceAccount(_) => vec![("gcs-key-type", "service".into()), ("gcs-key", SERVICE_ACCOUNT.into())],
                GoogleLogin::Instance => vec![("gcs-key-type", "auto".into())],
            }),
            Self::Azure { endpoint, account, container, login } => {
                let address = origin(endpoint)?;
                let (endpoint, uri_style) = match address.split_once(&format!("//{account}.")) {
                    Some((scheme, service)) => (format!("{scheme}//{service}"), UriStyle::Host),
                    None => (address, UriStyle::Path),
                };
                let location = [("type", "azure".into()), ("azure-endpoint", endpoint.into()), ("azure-account", account.into()), ("azure-container", container.into())];
                (chain!(location, [("azure-uri-style", uri_style.to_string().into())]).collect(), match login {
                    AzureLogin::SharedKey(key) => vec![("azure-key-type", "shared".into()), ("azure-key", key.expose_secret().into())],
                    AzureLogin::SharedAccessSignature(signature) => vec![("azure-key-type", "sas".into()), ("azure-key", signature.expose_secret().into())],
                    AzureLogin::ManagedIdentity => vec![("azure-key-type", "auto".into())],
                })
            }
        };
        Ok(location.into_iter().chain(login).collect())
    }
}

#[cfg(feature = "accounts")]
impl TryFrom<&Bucket> for Store {
    type Error = ProviderError;

    fn try_from(bucket: &Bucket) -> Result<Self, ProviderError> {
        let (provider, name) = (bucket.provider, bucket.name.clone());
        let endpoint = Url::parse(&bucket.endpoint).map_err(ProviderError::sdk(provider, "address the bucket"))?;
        let uri_style = if provider == Provider::Aws && !name.contains('.') { UriStyle::Host } else { UriStyle::Path };
        match (&bucket.service, bucket.login.clone().map_err(|refusal| provider.refuse(&name, refusal))?) {
            (Service::S3 { region, .. }, Login::AccessKey { id, secret }) =>
                Ok(Self::S3 { endpoint, region: region.clone(), bucket: name, uri_style, login: S3Login::AccessKey { id: id.into(), secret, token: None } }),
            (Service::S3 { region, .. }, Login::Machine) => Ok(Self::S3 { endpoint, region: region.clone(), bucket: name, uri_style, login: S3Login::InstanceRole }),
            (Service::Azure { account, .. }, Login::Machine) => Ok(Self::Azure { endpoint, account: account.clone(), container: name, login: AzureLogin::ManagedIdentity }),
            (Service::Google(_), Login::ServiceAccount(key)) => Ok(Self::Google { endpoint, bucket: name, login: GoogleLogin::ServiceAccount(key) }),
            (Service::Google(_), Login::Machine) => Ok(Self::Google { endpoint, bucket: name, login: GoogleLogin::Instance }),
            _ => Err(provider.refuse(&name, Refusal::Unsupported("pgBackRest signs in there in another way"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum UriStyle {
    Host,
    Path,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum S3Login<Secret = SecretString> {
    AccessKey { id: Secret, secret: Secret, token: Option<Secret> },
    InstanceRole,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GoogleLogin<Secret = SecretString> {
    ServiceAccount(Secret),
    Instance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AzureLogin<Secret = SecretString> {
    SharedKey(Secret),
    SharedAccessSignature(Secret),
    ManagedIdentity,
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
        let error = code.and_then(ErrorType::from_repr).or_else(|| ErrorType::reported(&output));
        Self { stanza: stanza.clone(), command, fault: error.map_or(Fault::Other, Fault::from), source: Diagnostic(output) }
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

impl From<ErrorType> for Fault {
    fn from(error: ErrorType) -> Self {
        match error {
            ErrorType::Checksum | ErrorType::FileInvalid | ErrorType::Format | ErrorType::Crypto => Self::Damaged,
            ErrorType::Protocol | ErrorType::Access => Self::StoreRefused,
            ErrorType::HostConnect | ErrorType::Service => Self::StoreUnreachable,
            ErrorType::ArchiveMismatch | ErrorType::BackupMismatch | ErrorType::DbMismatch => Self::OtherCluster,
            ErrorType::ArchiveDuplicate => Self::WalDiverged,
            ErrorType::ArchiveTimeout => Self::WalDelayed,
            ErrorType::LockAcquire => Self::Locked,
            ErrorType::DbConnect => Self::WriterUnreachable,
            ErrorType::BackupSetInvalid => Self::NoBaseBackup,
        }
    }
}

impl From<Fault> for Cause {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Locked | Fault::WalDelayed => Self::Busy,
            Fault::StoreUnreachable | Fault::WriterUnreachable => Self::Unreachable,
            Fault::StoreRefused => Self::Forbidden,
            Fault::WalDiverged | Fault::OtherCluster | Fault::NoBaseBackup | Fault::Damaged | Fault::Other => Self::Refused,
        }
    }
}

#[derive(Clone, Copy, strum::EnumString, strum::FromRepr)]
#[repr(u32)]
enum ErrorType {
    Checksum = 26,
    FileInvalid = 28,
    Format = 29,
    Protocol = 39,
    ArchiveMismatch = 44,
    ArchiveDuplicate = 45,
    HostConnect = 49,
    LockAcquire = 50,
    BackupMismatch = 51,
    DbConnect = 56,
    DbMismatch = 58,
    BackupSetInvalid = 75,
    ArchiveTimeout = 82,
    Crypto = 95,
    Service = 101,
    Access = 105,
}

impl ErrorType {
    fn reported(output: &str) -> Option<Self> {
        let bracketed = output.split('[').skip(1).filter_map(|rest| rest.split_once(']'));
        bracketed.map(|(word, _)| word).find_map(|word| match word.parse() {
            Ok(code) => Self::from_repr(code),
            Err(_) => word.strip_suffix("Error")?.parse().ok(),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
