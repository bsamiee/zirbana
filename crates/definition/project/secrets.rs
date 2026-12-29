use core::{fmt, num::NonZero};

use schemars::JsonSchema;
use serde::de::{Error, MapAccess, Visitor};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::environment::Environment;
use crate::names::{Endpoint, Folder, HttpsEndpoint, VariableName};
use crate::project::Document;
use crate::provider::ProviderName;
use crate::schema::{builder, record};

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(
    rename = "SecretSources",
    description = "Independent sources for application values and for the credentials of suppliers, state and exchange. Omitted environment fields inherit the backend's choice."
)]
pub struct Sources {
    #[schemars(description = "Program settings, build inputs, telemetry headers and alert destinations.")]
    pub application: Option<Source> = None,
    #[schemars(description = "Machine keys, cloud and registry logins, archive and deletion credentials.")]
    pub suppliers: Option<Source> = None,
    #[schemars(description = "State store credentials and the `ZIRBANA_ROOT_KEY` identity.")]
    pub state: Option<Source> = None,
    #[schemars(description = "Credentials of the store in `exchange`. Omit to use those of `state`.")]
    pub exchange: Option<Source> = None,
}

#[derive(Debug, Clone, Copy)]
pub struct Resolved<'source> {
    pub application: &'source Source,
    pub suppliers: &'source Source,
    pub state: &'source Source,
    pub exchange: &'source Source,
}

impl Document {
    #[must_use]
    pub fn secret_sources<'source>(&'source self, environment: Option<&'source Environment>) -> Resolved<'source> {
        let selected = environment.map(|named| &named.secrets);
        let application = selected.map_or(self.local.secrets.as_ref(), |named| named.application.as_ref());
        let ambient = &Source::Environment(ProcessEnvironment);
        let state = selected.and_then(|named| named.state.as_ref()).or(self.secrets.state.as_ref()).unwrap_or(ambient);
        Resolved {
            application: application.or(self.secrets.application.as_ref()).unwrap_or(ambient),
            suppliers: selected.and_then(|named| named.suppliers.as_ref()).or(self.secrets.suppliers.as_ref()).unwrap_or(ambient),
            state,
            exchange: selected.and_then(|named| named.exchange.as_ref()).or(self.secrets.exchange.as_ref()).unwrap_or(state),
        }
    }
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "SecretSource", description = "Existing source of named secret values. The definition holds locations and credential variable names.")]
pub enum Source {
    #[serde(rename = "environmentSecrets")]
    #[schemars(description = "Read from the engine's process environment. Supplier and state clients can also use the machine's cloud identity.", transform = builder(&[]))]
    Environment(ProcessEnvironment),
    #[serde(rename = "sealedFile")]
    #[schemars(description = "An age file relative to the project folder, holding a JSON object of string values.", transform = builder(&["file", "identity"]))]
    Sealed { file: Folder, identity: Identity },
    #[serde(rename = "doppler.project")]
    #[schemars(description = "Secret values of an existing Doppler project and config.", transform = builder(&["project", "config"]))]
    Doppler {
        project: ProviderName,
        config: ProviderName,
        #[schemars(description = "Variable holding the Doppler token. Omit to read `DOPPLER_TOKEN`.")]
        token: Option<VariableName>,
    },
    #[serde(rename = "aws.secretsManager")]
    #[schemars(description = "An AWS Secrets Manager secret holding a JSON object of string values.", transform = builder(&["secret"]))]
    AwsSecretsManager {
        #[schemars(description = "Secret name or ARN.")]
        secret: ProviderName,
        #[schemars(description = "AWS region. Omit to use the region of the active AWS configuration.")]
        region: Option<ProviderName>,
        #[schemars(description = "Version stage. Omit to read AWSCURRENT.")]
        stage: Option<ProviderName>,
        #[schemars(description = "Credential variable prefix. Omit to allow the machine's AWS identity.")]
        credential: Option<VariableName>,
    },
    #[serde(rename = "google.secretManager")]
    #[schemars(description = "A Google Secret Manager version holding a JSON object of string values.", transform = builder(&["secret"]))]
    GoogleSecretManager {
        #[schemars(description = "Full secret resource name, such as projects/my-project/secrets/application.")]
        secret: ProviderName,
        #[schemars(description = "Version number or alias. Omit to read latest.")]
        version: Option<ProviderName>,
        #[schemars(description = "API endpoint for a regional secret. Omit to use the global endpoint.")]
        endpoint: Option<HttpsEndpoint>,
        #[schemars(description = "Credential variable prefix. Omit to allow Google Application Default Credentials.")]
        credential: Option<VariableName>,
    },
    #[serde(rename = "azure.keyVault")]
    #[schemars(description = "An Azure Key Vault secret holding a JSON object of string values.", transform = builder(&["vault", "secret"]))]
    AzureKeyVault {
        vault: HttpsEndpoint,
        secret: ProviderName,
        #[schemars(description = "Version identifier. Omit to read the current version.")]
        version: Option<ProviderName>,
        #[schemars(description = "Credential variable prefix. Omit to allow the machine's Azure identity.")]
        credential: Option<VariableName>,
    },
    #[serde(rename = "openBao")]
    #[schemars(description = "An OpenBao KV v2 entry holding string values.", transform = builder(&["endpoint", "mount", "path"]))]
    OpenBao {
        endpoint: Endpoint,
        mount: ProviderName,
        path: ProviderName,
        #[schemars(description = "Version number. Omit to read the current entry.")]
        version: Option<NonZero<u64>>,
        #[schemars(description = "Namespace containing the mount.")]
        namespace: Option<ProviderName>,
        #[schemars(description = "Variable holding the OpenBao token. Omit to read `BAO_TOKEN`.")]
        token: Option<VariableName>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, JsonSchema)]
#[schemars(inline, extend("type" = "object", "additionalProperties" = false))]
pub struct ProcessEnvironment;

impl Serialize for ProcessEnvironment {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_struct(stringify!(ProcessEnvironment), 0)?.end() }
}

impl<'de> Deserialize<'de> for ProcessEnvironment {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> { deserializer.deserialize_map(Self) }
}

impl<'de> Visitor<'de> for ProcessEnvironment {
    type Value = Self;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.write_str("an empty object") }

    fn visit_map<A: MapAccess<'de>>(self, mut options: A) -> Result<Self, A::Error> { options.next_key::<String>()?.map_or(Ok(self), |key| Err(Error::unknown_field(&key, &[]))) }
}

#[record(PartialOrd, Ord)]
#[serde(untagged)]
#[schemars(rename = "SealedFileIdentity", description = "Location of the age post-quantum identity that opens the sealed file.")]
pub enum Identity {
    #[schemars(description = "Environment variable holding the identity.")]
    Variable(VariableName),
    File {
        #[schemars(description = "Identity file relative to the engine user's home directory.")]
        file: Folder,
    },
}
