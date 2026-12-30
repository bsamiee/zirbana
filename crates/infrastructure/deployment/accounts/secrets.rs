use core::cell::RefCell;
use std::collections::BTreeMap;
use std::env;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use futures::FutureExt;
use futures::future::{BoxFuture, OptionFuture, Shared};
use heck::AsShoutySnakeCase;
use secrecy::{ExposeSecret, SecretString};
use tokio::{sync::OnceCell, task, task_local};
use zirbana::environment::Environment;
use zirbana::literal;
use zirbana::names::VariableName;
use zirbana::project::Document;
use zirbana::registry;
use zirbana::secrets::{Identity, ProcessEnvironment, Source};
use zirbana_accounts::{ProviderError, SecretVersion, aws, doppler, openbao};
use zirbana_registry::credentials::{CredentialError, InvalidHost};
use zirbana_registry::{AuthConfig, Client, Connection, Credential, Credentials};
use zirbana_state::StateKey;

use super::credentials::{Azure, DOPPLER_TOKEN, Google, Secret};
use super::{AccountError, Accounts};
use crate::FailureClass;
use crate::host::Host;

// --- [VALUES] --------------------------------------------------------------------------

task_local! {
    static READS: Reads;
}

// --- [TYPES] ---------------------------------------------------------------------------

type Reading = Shared<BoxFuture<'static, Result<Secrets, Arc<AccountError>>>>;

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Lookup {
    source: Source,
    workspace: Option<PathBuf>,
    home: Option<PathBuf>,
}

impl Lookup {
    fn new(source: &Source, host: &Host) -> Self {
        let (workspace, home) = match source {
            Source::Sealed { identity: Identity::File { .. }, .. } => (Some(host.workspace().to_owned()), Some(host.home.clone())),
            Source::Sealed { identity: Identity::Variable(_), .. } => (Some(host.workspace().to_owned()), None),
            Source::Environment(_) | Source::Doppler { .. } | Source::AwsSecretsManager { .. } | Source::GoogleSecretManager { .. } | Source::AzureKeyVault { .. } | Source::OpenBao { .. } =>
                (None, None),
        };
        Self { source: source.clone(), workspace, home }
    }
}

#[derive(Default)]
struct Reads {
    inherited: core::cell::OnceCell<Accounts>,
    sources: RefCell<BTreeMap<Lookup, Reading>>,
}

#[derive(Debug, Clone, Default)]
pub struct Secrets {
    pub names: Arc<BTreeMap<String, SecretString>>,
    blank: Arc<BTreeMap<String, SecretString>>,
    ambient: bool,
}

impl Secrets {
    #[must_use]
    pub fn new(names: BTreeMap<String, SecretString>, ambient: bool) -> Self {
        let (blank, names) = names.into_iter().partition::<BTreeMap<_, _>, _>(|(_, value)| value.expose_secret().trim().is_empty());
        Self { names: Arc::new(names), blank: Arc::new(blank), ambient }
    }

    pub(crate) fn stated(&self, name: &VariableName) -> Option<&SecretString> { [&self.names, &self.blank].into_iter().find_map(|values| values.get(name.as_ref())) }

    // --- [SCOPES]

    pub(crate) async fn fresh<T>(work: impl Future<Output = T>) -> T { READS.scope(Reads::default(), work).await }

    pub(crate) async fn during<T>(work: impl Future<Output = T>) -> T {
        match READS.try_with(|_| ()) {
            Ok(()) => work.await,
            Err(_) => Self::fresh(work).await,
        }
    }

    pub async fn application(document: &Document, environment: Option<&Environment>, host: &Host) -> Result<Self, AccountError> {
        let held = Self::read(document.secret_sources(environment).application, host).await?;
        Ok(match environment.filter(|named| named.preview) {
            Some(preview) => {
                let prefix = format!("{}__", AsShoutySnakeCase(preview.id.name().as_ref()));
                let names = held.names.iter().filter_map(|(name, value)| Some((name.strip_prefix(&prefix)?.to_owned(), value.clone()))).collect();
                Self::new(names, false)
            }
            None => held,
        })
    }

    pub(crate) async fn application_if(document: &Document, environment: Option<&Environment>, host: &Host, needed: bool) -> Result<Self, AccountError> {
        OptionFuture::from(needed.then(|| Self::application(document, environment, host))).await.transpose().map(Option::unwrap_or_default)
    }

    pub async fn suppliers(document: &Document, environment: Option<&Environment>, host: &Host) -> Result<Self, AccountError> { Self::read(document.secret_sources(environment).suppliers, host).await }

    pub async fn state(document: &Document, environment: Option<&Environment>, host: &Host) -> Result<Self, AccountError> { Self::read(document.secret_sources(environment).state, host).await }

    pub(crate) async fn exchange(document: &Document, environment: Option<&Environment>, host: &Host) -> Result<Self, AccountError> {
        Self::read(document.secret_sources(environment).exchange, host).await
    }

    pub(crate) async fn caller(host: &Host) -> Result<Self, AccountError> { Self::read(&Source::Environment(ProcessEnvironment), host).await }

    // --- [CLIENTS]

    #[must_use]
    pub fn accounts(&self) -> Accounts { Accounts { credentials: self.clone(), ..Accounts::default() } }

    pub(crate) const fn is_ambient(&self) -> bool { self.ambient }

    pub(crate) fn registry(&self, declared: &Document, host: &Host) -> Result<Client, InvalidHost> { registry(declared, self.docker_config(host)) }

    pub(crate) fn supplier_registry(document: &Document, environment: Option<&Environment>, host: &Host) -> Result<Client, InvalidHost> {
        registry(document, SupplierLogins { source: document.secret_sources(environment).suppliers.clone(), host: host.clone(), config: OnceCell::new() })
    }

    fn docker_config(&self, host: &Host) -> AuthConfig {
        let file = self.ambient.then(|| AuthConfig::user(&host.home)).and_then(|inherited| inherited.file);
        AuthConfig { document: self.names.get(AuthConfig::VARIABLE).cloned(), file, ..AuthConfig::default() }
    }

    // --- [SOURCES]

    pub(crate) async fn read(source: &Source, host: &Host) -> Result<Self, AccountError> {
        let reading = || {
            let (source, host) = (source.clone(), host.clone());
            async move { Self::fetch(&source, &host).await.map_err(Arc::new) }.boxed().shared()
        };
        let Ok(reading) = READS.try_with(|reads| reads.sources.borrow_mut().entry(Lookup::new(source, host)).or_insert_with(reading).clone()) else {
            return Box::pin(Self::fetch(source, host)).await;
        };
        reading.clone().await.map_err(|failure| {
            READS.with(|reads| reads.sources.borrow_mut().retain(|_, shared| !shared.ptr_eq(&reading)));
            AccountError::Source(failure)
        })
    }

    async fn fetch(source: &Source, host: &Host) -> Result<Self, AccountError> {
        let bootstrap = || READS.try_with(|reads| reads.inherited.get_or_init(Self::inherited).clone()).unwrap_or_else(|_| Self::inherited());
        let variable = |name: &VariableName, target: String| {
            bootstrap().credentials.names.get(name.as_ref()).cloned().ok_or_else(|| AccountError::MissingCredential { target, credential: Secret::Named(name.clone()) })
        };
        let names = match source {
            Source::Environment(_) => return Ok(bootstrap().credentials),
            Source::Sealed { file, identity } => {
                let path = host.workspace().join(&**file);
                let target = format!("sealed file `{}`", path.display());
                let unread = |cause| AccountError::Unusable { target: target.clone(), source: cause };
                let identity = match identity {
                    Identity::Variable(identity) => variable(identity, target.clone())?,
                    Identity::File { file: key } => SecretString::from(fs_err::tokio::read_to_string(host.home.join(&**key)).await.map_err(|error| unread(error.into()))?),
                };
                let contents = task::spawn_blocking(move || {
                    let key = identity.expose_secret().parse::<StateKey>()?;
                    Ok::<_, Box<dyn core::error::Error + Send + Sync>>(key.open(&fs_err::read(path)?)?)
                })
                .await
                .map_err(|error| unread(error.into()))?
                .map_err(unread)?;
                values(contents.expose_secret(), || target)?
            }
            Source::Doppler { project, config, token } => {
                let target = || format!("Doppler config `{config}` of project `{project}`");
                let identity = token.clone().unwrap_or_else(|| literal!(VariableName, DOPPLER_TOKEN));
                doppler::Client::connect(variable(&identity, target())?.expose_secret())?
                    .download(project, config)
                    .await
                    .map_err(ProviderError::unread(target()))?
                    .ok_or_else(|| AccountError::Unavailable { target: target(), missing: "config" })?
            }
            Source::AwsSecretsManager { secret, region, stage, credential } => {
                let target = format!("AWS Secrets Manager secret `{secret}`");
                let configured = bootstrap().scope(credential.as_ref()).aws(region.as_deref(), &target).await?;
                payload(aws::secret(configured.config(), secret, stage.as_deref()).await, target)?
            }
            Source::GoogleSecretManager { secret, version, endpoint, credential } => {
                let target = format!("Google Secret Manager secret `{secret}`");
                let client = bootstrap().scope(credential.as_ref()).client(Google, &target).await?;
                payload(client.secret(secret, version.as_deref(), endpoint.as_ref().map(AsRef::as_ref)).await, target)?
            }
            Source::AzureKeyVault { vault, secret, version, credential } => {
                let target = format!("Azure Key Vault secret `{secret}` at {vault}");
                let client = bootstrap().scope(credential.as_ref()).client(Azure, &target).await?;
                payload(client.secret(vault.as_ref(), secret, version.as_deref()).await, target)?
            }
            Source::OpenBao { endpoint, mount, path, version, namespace, token } => {
                let target = || format!("OpenBao entry `{mount}/{path}` at {endpoint}");
                let identity = token.clone().unwrap_or_else(|| literal!(VariableName, "BAO_TOKEN"));
                openbao::Client::connect(endpoint.as_ref().clone(), variable(&identity, target())?.expose_secret())?
                    .secret(mount, path, *version, namespace.as_deref())
                    .await
                    .map_err(ProviderError::unread(target()))?
                    .ok_or_else(|| AccountError::Unavailable { target: target(), missing: "entry" })?
                    .value
            }
        };
        Ok(Self::new(names, false))
    }

    fn inherited() -> Accounts { Self::new(env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?.into()))).collect(), true).accounts() }
}

#[derive(Debug)]
struct SupplierLogins {
    source: Source,
    host: Host,
    config: OnceCell<AuthConfig>,
}

impl Credentials for SupplierLogins {
    fn find<'lookup>(&'lookup self, registry: &'lookup zirbana_registry::Host) -> BoxFuture<'lookup, Result<Option<Credential>, CredentialError>> {
        async move {
            let read = self.config.get_or_try_init(async || Ok::<_, AccountError>(Secrets::read(&self.source, &self.host).await?.docker_config(&self.host))).await;
            let failed = |source: AccountError| CredentialError::Provider { host: registry.clone(), source: Arc::new(io::Error::new(FailureClass::from(&source).into(), source)) };
            read.map_err(failed)?.find(registry).await
        }
        .boxed()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn registry(declared: &Document, credentials: impl Credentials + 'static) -> Result<Client, InvalidHost> {
    let connections = declared.registries.iter().map(|(server, connection)| {
        let connection = match connection {
            registry::Connection::Http => Connection::Http,
            registry::Connection::Authority(certificate) => Connection::Authority(certificate.to_string()),
        };
        Ok((server.as_ref().parse()?, connection))
    });
    Ok(Client::new(credentials).with_connections(connections.collect::<Result<_, _>>()?))
}

fn payload<T: AsRef<[u8]> + ?Sized>(reply: Result<Option<SecretVersion<impl ExposeSecret<T>>>, ProviderError>, target: String) -> Result<BTreeMap<String, SecretString>, AccountError> {
    let SecretVersion { value, version } = reply.map_err(ProviderError::unread(&target))?.ok_or_else(|| AccountError::Unavailable { target: target.clone(), missing: "secret value" })?;
    values(value.expose_secret().as_ref(), || match version {
        Some(version) => format!("{target}, version `{version}`"),
        None => target,
    })
}

fn values(bytes: &[u8], target: impl FnOnce() -> String) -> Result<BTreeMap<String, SecretString>, AccountError> {
    zirbana::decoding::read(bytes).map_err(|error| AccountError::Unusable { target: target(), source: format!("expected a JSON object of string values at {}", error.path()).into() })
}
