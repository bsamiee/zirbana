use std::collections::BTreeMap;
use std::env;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::FutureExt;
use futures::future::{BoxFuture, OptionFuture, Shared};
use heck::AsShoutySnakeCase;
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use tokio::{sync::OnceCell, task};
use zirbana::environment::Environment;
use zirbana::literal;
use zirbana::names::VariableName;
use zirbana::project::Document;
use zirbana::registry;
use zirbana::secrets::{Identity, Source};
use zirbana::values::View;
use zirbana_accounts::{Cache, ProviderError, SecretVersion, aws, doppler, openbao};
use zirbana_registry::credentials::{CredentialError, InvalidHost};
use zirbana_registry::{AuthConfig, Client, Connection, Credential, Credentials};
use zirbana_state::StateKey;

use super::credentials::{Azure, DOPPLER_TOKEN, Google, Secret};
use super::{AccountError, Accounts, Supply};
use crate::Classified;
use crate::host::{Host, Run};

// --- [TYPES] ---------------------------------------------------------------------------

type Reading = Shared<BoxFuture<'static, Result<Secrets, Arc<AccountError>>>>;

#[derive(Debug, Clone, Default)]
pub struct Secrets {
    pub names: Arc<BTreeMap<String, SecretString>>,
    blank: Arc<BTreeMap<String, SecretString>>,
    ambient: bool,
}

impl Secrets {
    pub fn new(names: BTreeMap<String, SecretString>, ambient: bool) -> Self {
        let (blank, names) = names.into_iter().partition::<BTreeMap<_, _>, _>(|(_, value)| value.expose_secret().trim().is_empty());
        Self { names: Arc::new(names), blank: Arc::new(blank), ambient }
    }

    pub(crate) fn stated(&self, name: &VariableName) -> Option<&SecretString> { [&self.names, &self.blank].into_iter().find_map(|values| values.get(name.as_ref())) }

    // --- [SOURCES]

    pub async fn application(view: &View<'_>, run: &Run, host: &Host) -> Result<Self, AccountError> {
        let held = Self::read(view.secret_sources().application, &run.reads, host).await?;
        let Environment { id, preview: true, .. } = view.environment else { return Ok(held) };
        let prefix = format!("{}__", AsShoutySnakeCase(id.name().as_ref()));
        let own = held.names.iter().filter_map(|(name, value)| Some((name.strip_prefix(&prefix)?.to_owned(), value.clone())));
        Ok(Self::new(own.collect(), false))
    }

    pub(crate) async fn application_if(view: &View<'_>, run: &Run, host: &Host, needed: bool) -> Result<Self, AccountError> {
        OptionFuture::from(needed.then(|| Self::application(view, run, host))).await.transpose().map(Option::unwrap_or_default)
    }

    pub(crate) async fn read(source: &Source, reads: &Cache, host: &Host) -> Result<Self, AccountError> {
        let Ok(inherited) = reads.get("", async || Ok::<_, !>(Self::inherited())).await;
        let key = format!("{} {} {}", json!(source), host.workspace().display(), host.home.display());
        let is_usable = |reading: &Reading| !matches!(reading.peek(), Some(Err(_)));
        let reading = async || {
            let (source, host) = (source.clone(), host.clone());
            Ok::<_, !>(async move { Self::fetch(&source, &inherited, &host).await.map_err(Arc::new) }.boxed().shared())
        };
        let Ok(reading) = reads.renewed(&key, is_usable, reading).await;
        reading.await.map_err(AccountError::Source)
    }

    fn fetch<'source>(source: &'source Source, inherited: &'source Accounts, host: &'source Host) -> BoxFuture<'source, Result<Self, AccountError>> {
        Box::pin(async move {
            let environment = inherited.credentials().await?;
            let variable = |name: &VariableName, target: &str| {
                let missing = || AccountError::MissingCredential { target: target.to_owned(), credential: Secret::Named(name.clone()) };
                environment.names.get(name.as_ref()).ok_or_else(missing)
            };
            let names = match source {
                Source::Environment {} => return Ok(environment.clone()),
                Source::Sealed { file, identity } => {
                    let path = host.workspace().join(&**file);
                    let target = format!("sealed file `{}`", path.display());
                    let unread = |cause| AccountError::Unusable { target: target.clone(), source: cause };
                    let identity = match identity {
                        Identity::Variable(identity) => variable(identity, &target)?.clone(),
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
                    let (target, usual) = (format!("Doppler config `{config}` of project `{project}`"), literal!(VariableName, DOPPLER_TOKEN));
                    let client = doppler::Client::connect(variable(token.as_ref().unwrap_or(&usual), &target)?.expose_secret())?;
                    supplied(client.download(project, config).await, &target, "config")?
                }
                Source::AwsSecretsManager { secret, region, stage, credential } => {
                    let target = format!("AWS Secrets Manager secret `{secret}`");
                    let configured = inherited.scope(credential.as_ref()).aws(region.as_deref(), &target).await?;
                    payload(aws::secret(configured.config(), secret, stage.as_deref()).await, &target)?
                }
                Source::GoogleSecretManager { secret, version, endpoint, credential } => {
                    let target = format!("Google Secret Manager secret `{secret}`");
                    let client = inherited.scope(credential.as_ref()).client(Google, &target).await?;
                    payload(client.secret(secret, version.as_deref(), endpoint.as_ref().map(AsRef::as_ref)).await, &target)?
                }
                Source::AzureKeyVault { vault, secret, version, credential } => {
                    let target = format!("Azure Key Vault secret `{secret}` at {vault}");
                    let client = inherited.scope(credential.as_ref()).client(Azure, &target).await?;
                    payload(client.secret(vault.as_ref(), secret, version.as_deref()).await, &target)?
                }
                Source::OpenBao { endpoint, mount, path, version, namespace, token } => {
                    let (target, usual) = (format!("OpenBao entry `{mount}/{path}` at {endpoint}"), literal!(VariableName, "BAO_TOKEN"));
                    let client = openbao::Client::connect(endpoint.as_ref().clone(), variable(token.as_ref().unwrap_or(&usual), &target)?.expose_secret())?;
                    supplied(client.secret(mount, path, *version, namespace.as_deref()).await, &target, "entry")?.value
                }
            };
            Ok(Self::new(names, false))
        })
    }

    fn inherited() -> Accounts { Self::new(env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?.into()))).collect(), true).accounts() }

    // --- [CLIENTS]

    pub fn accounts(&self) -> Accounts { Accounts::over(Supply { origin: None, secrets: OnceCell::new_with(Some(self.clone())) }) }

    pub(crate) const fn is_ambient(&self) -> bool { self.ambient }

    fn docker_config(&self, home: &Path) -> AuthConfig {
        let file = self.ambient.then(|| AuthConfig::user(home)).and_then(|inherited| inherited.file);
        AuthConfig { document: self.names.get(AuthConfig::VARIABLE).cloned(), file, ..AuthConfig::default() }
    }
}

#[derive(Debug)]
struct RegistryLogins {
    accounts: Accounts,
    home: PathBuf,
    config: OnceCell<AuthConfig>,
}

impl Credentials for RegistryLogins {
    fn find<'lookup>(&'lookup self, registry: &'lookup zirbana_registry::Host) -> BoxFuture<'lookup, Result<Option<Credential>, CredentialError>> {
        async move {
            let read = self.config.get_or_try_init(async || Ok::<_, AccountError>(self.accounts.credentials().await?.docker_config(&self.home))).await;
            let failed = |source: AccountError| CredentialError::Provider { host: registry.clone(), source: Arc::new(io::Error::new(source.class().into(), source)) };
            read.map_err(failed)?.find(registry).await
        }
        .boxed()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) fn caller(run: &Run, host: &Host) -> Self { Self::read(&Source::Environment {}, run, host) }

    pub(crate) fn registry(&self, declared: &Document, host: &Host) -> Result<Client, InvalidHost> {
        let connections = declared.registries.iter().map(|(server, connection)| {
            let connection = match connection {
                registry::Connection::Http => Connection::Http,
                registry::Connection::Authority(certificate) => Connection::Authority(certificate.to_string()),
            };
            Ok((server.as_ref().parse()?, connection))
        });
        let logins = RegistryLogins { accounts: self.clone(), home: host.home.clone(), config: OnceCell::new() };
        Ok(Client::new(logins).with_connections(connections.collect::<Result<_, _>>()?))
    }
}

fn supplied<T>(reply: Result<Option<T>, ProviderError>, target: &str, part: &'static str) -> Result<T, AccountError> {
    reply.map_err(ProviderError::unread(target))?.ok_or_else(|| AccountError::Unavailable { target: target.to_owned(), missing: part })
}

fn payload<T: AsRef<[u8]> + ?Sized>(reply: Result<Option<SecretVersion<impl ExposeSecret<T>>>, ProviderError>, target: &str) -> Result<BTreeMap<String, SecretString>, AccountError> {
    let SecretVersion { value, version } = supplied(reply, target, "secret value")?;
    values(value.expose_secret().as_ref(), || version.map_or_else(|| target.to_owned(), |version| format!("{target}, version `{version}`")))
}

fn values(bytes: &[u8], target: impl FnOnce() -> String) -> Result<BTreeMap<String, SecretString>, AccountError> {
    zirbana::decoding::read(bytes).map_err(|error| AccountError::Unusable { target: target(), source: format!("expected a JSON object of string values at {}", error.path()).into() })
}
