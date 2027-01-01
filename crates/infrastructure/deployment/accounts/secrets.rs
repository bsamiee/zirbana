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
use zirbana::errors::prefixed;
use zirbana::names::VariableName;
use zirbana::project::Document;
use zirbana::registry;
use zirbana::secrets::{Identity, Source};
use zirbana::{View, literal};
use zirbana_accounts::{Cache, SecretVersion, aws, doppler, openbao};
use zirbana_registry::credentials::{CredentialError, InvalidHost};
use zirbana_registry::{AuthConfig, Client, Connection, Credential, Credentials};
use zirbana_state::StateKey;

use super::credentials::{Azure, DOPPLER_TOKEN, Google, Secret};
use super::{Accounts, MissingCredential, Supply};
use crate::host::{Host, Run};
use crate::{DeploymentError, FailureClass, during};

// --- [TYPES] ---------------------------------------------------------------------------

type Reading = Shared<BoxFuture<'static, Result<Secrets, DeploymentError>>>;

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

    pub(crate) fn require(&self, name: &VariableName) -> Result<&SecretString, MissingCredential> { self.names.get(name.as_ref()).ok_or_else(|| MissingCredential(Secret::Named(name.clone()))) }
    pub(crate) fn stated(&self, name: &VariableName) -> Option<&SecretString> { [&self.names, &self.blank].into_iter().find_map(|values| values.get(name.as_ref())) }
    pub(crate) const fn is_ambient(&self) -> bool { self.ambient }

    // --- [SOURCES]

    pub async fn application(view: &View<'_>, run: &Run, host: &Host) -> Result<Self, DeploymentError> {
        let held = Self::read(view.secret_sources().application, &run.reads, host).await?;
        let Environment { id, preview: true, .. } = view.environment else { return Ok(held) };
        let prefix = format!("{}__", AsShoutySnakeCase(id.name().as_ref()));
        let own = held.names.iter().filter_map(|(name, value)| Some((name.strip_prefix(&prefix)?.to_owned(), value.clone())));
        Ok(Self::new(own.collect(), false))
    }

    pub(crate) async fn application_if(view: &View<'_>, run: &Run, host: &Host, needed: bool) -> Result<Self, DeploymentError> {
        OptionFuture::from(needed.then(|| Self::application(view, run, host))).await.transpose().map(Option::unwrap_or_default)
    }

    pub(crate) async fn read(source: &Source, reads: &Cache, host: &Host) -> Result<Self, DeploymentError> {
        let Ok(inherited) = reads.get("", async || Ok::<_, !>(Self::inherited())).await;
        let key = format!("{} {} {}", json!(source), host.workspace().display(), host.home.display());
        let is_usable = |reading: &Reading| !matches!(reading.peek(), Some(Err(_)));
        let reading = async || {
            let (source, host) = (source.clone(), host.clone());
            Ok::<_, !>(async move { Self::fetch(&source, &inherited, &host).await.map_err(during(format_args!("read {source}"))) }.boxed().shared())
        };
        let Ok(reading) = reads.renewed(&key, is_usable, reading).await;
        reading.await
    }

    fn fetch<'source>(source: &'source Source, inherited: &'source Accounts, host: &'source Host) -> BoxFuture<'source, Result<Self, DeploymentError>> {
        Box::pin(async move {
            let environment = inherited.credentials().await?;
            let names = match source {
                Source::Environment {} => return Ok(environment.clone()),
                Source::Sealed { file, identity } => {
                    let path = host.workspace().join(&**file);
                    let identity = match identity {
                        Identity::Variable(identity) => environment.require(identity)?.clone(),
                        Identity::File { file: key } => SecretString::from(fs_err::tokio::read_to_string(host.home.join(&**key)).await?),
                    };
                    let opening = task::spawn_blocking(move || Ok::<_, DeploymentError>(identity.expose_secret().parse::<StateKey>()?.open(&fs_err::read(path)?)?));
                    values(opening.await.map_err(io::Error::from)??.expose_secret())?
                }
                Source::Doppler { project, config, token } => {
                    let client = doppler::Client::connect(environment.require(token.as_ref().unwrap_or(&literal!(VariableName, DOPPLER_TOKEN)))?.expose_secret())?;
                    client.download(project, config).await?
                }
                Source::AwsSecretsManager { secret, region, stage, credential } => {
                    let configured = inherited.scope(credential.as_ref()).aws(region.as_deref()).await?;
                    payload(aws::secret(configured.config(), secret, stage.as_deref()).await?)?
                }
                Source::GoogleSecretManager { secret, version, endpoint, credential } => {
                    let client = inherited.scope(credential.as_ref()).client(Google).await?;
                    payload(client.secret(secret, version.as_deref(), endpoint.as_ref().map(AsRef::as_ref)).await?)?
                }
                Source::AzureKeyVault { vault, secret, version, credential } => {
                    let client = inherited.scope(credential.as_ref()).client(Azure).await?;
                    payload(client.secret(vault.as_ref(), secret, version.as_deref()).await?)?
                }
                Source::OpenBao { endpoint, mount, path, version, namespace, token } => {
                    let client = openbao::Client::connect(endpoint.as_ref().clone(), environment.require(token.as_ref().unwrap_or(&literal!(VariableName, "BAO_TOKEN")))?.expose_secret())?;
                    client.secret(mount, path, *version, namespace.as_deref()).await?.value
                }
            };
            Ok(Self::new(names, false))
        })
    }

    fn inherited() -> Accounts { Self::new(env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?.into()))).collect(), true).accounts() }

    // --- [CLIENTS]

    pub fn accounts(&self) -> Accounts { Accounts::over(Supply { origin: None, secrets: OnceCell::new_with(Some(self.clone())) }) }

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
            let read = self.config.get_or_try_init(async || Ok::<_, DeploymentError>(self.accounts.credentials().await?.docker_config(&self.home))).await;
            let failed = |source: DeploymentError| CredentialError::Provider { host: registry.clone(), source: Arc::new(io::Error::new(source.class().into(), source)) };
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

fn payload<T: AsRef<[u8]> + ?Sized>(SecretVersion { value, version }: SecretVersion<impl ExposeSecret<T>>) -> Result<BTreeMap<String, SecretString>, DeploymentError> {
    values(value.expose_secret().as_ref()).map_err(during(format_args!("decode its value{}", prefixed(" of version ", version.as_ref()))))
}

fn values(bytes: &[u8]) -> Result<BTreeMap<String, SecretString>, DeploymentError> {
    zirbana::decoding::read(bytes).map_err(|error| DeploymentError::reported(FailureClass::Refused, format!("it holds no JSON object of string values at {}", error.path())))
}
