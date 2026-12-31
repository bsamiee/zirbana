use core::str::FromStr;

use schemars::JsonSchema;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use url::Host;

use crate::errors::InvalidValue;
use crate::file::FilePath;
use crate::names::text;
use crate::provider::{ProviderAccount, ProviderScope, aws, azure, google};
use crate::reference::{Id, Kind, Origin, ResourceOptions};
use crate::schema::{builder, record};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Filesystem that several machines mount over NFS. State it as `storage` of a volume.", transform = builder(&["id", "source"]))]
pub struct SharedFilesystem {
    pub id: Id<{ Kind::SharedFilesystem }>,
    #[schemars(description = "Disk of this environment, directory of an NFS server outside it, or filesystem of a supplier.")]
    pub source: Source,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[record(derive_more::From)]
#[schemars(rename = "FilesystemSource", description = "Where a shared filesystem keeps its files.")]
pub enum Source {
    #[schemars(description = "Disk whose files the engine serves over NFS from the machine it is attached to.", transform = builder(&["disk"]))]
    Nfs {
        #[schemars(description = "Disk that holds the files. It needs a `filesystem`.")]
        disk: Id<{ Kind::Disk }>,
    },
    #[schemars(description = "Directory that an NFS server outside this environment exports.", transform = builder(&["location"]))]
    NfsExport { location: ExportLocation },
    #[serde(rename = "aws.efs")]
    #[schemars(transform = builder(&[]))]
    AwsEfs(aws::Efs),
    #[serde(rename = "azure.files")]
    #[schemars(transform = builder(&[]))]
    AzureFiles(azure::Files),
    #[serde(rename = "google.filestore")]
    #[schemars(transform = builder(&[]))]
    GoogleFilestore(google::Filestore),
}

impl Source {
    pub fn origin(&self) -> &Origin { self.supplied().map_or(&Origin::Create, |(_, origin)| origin) }

    pub fn provider_scope(&self) -> Option<ProviderScope<'_>> { self.supplied().map(|(scope, _)| scope) }

    fn supplied(&self) -> Option<(ProviderScope<'_>, &Origin)> {
        Some(match self {
            Self::AwsEfs(aws::Efs { region, zone, credential, origin, .. }) => (ProviderScope { zone: zone.as_deref(), ..ProviderAccount::Aws.scope(credential.as_ref(), Some(region)) }, origin),
            Self::AzureFiles(azure::Files { subscription, region, resource_group, credential, origin, .. }) =>
                (ProviderScope { placement: Some(resource_group), ..ProviderAccount::Azure { subscription }.scope(credential.as_ref(), Some(region)) }, origin),
            Self::GoogleFilestore(google::Filestore { project, location, credential, origin, .. }) => {
                let account = ProviderAccount::Google { project };
                let scope = match location {
                    google::Location::Region(region) => account.scope(credential.as_ref(), Some(region)),
                    google::Location::Zone(zone) => ProviderScope { zone: Some(zone), ..account.scope(credential.as_ref(), None) },
                };
                (scope, origin)
            }
            Self::Nfs { .. } | Self::NfsExport { .. } => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display, crate::Rewrite)]
#[schemars(with = "String", description = "Exported directory as `host:/path`, such as `nas.example.com:/archive`. An IPv6 address stands in brackets.")]
#[display("{host}:{path}")]
pub struct ExportLocation {
    pub host: Host,
    pub path: ExportPath,
}

impl FromStr for ExportLocation {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let parsed = text.split_once(":/").and_then(|(host, path)| Some(Self { host: Host::parse(host).ok()?, path: format!("/{path}").parse().ok()? }));
        parsed.ok_or_else(|| InvalidValue::new("an exported directory such as `nas.example.com:/archive`, with an IPv6 address in brackets", text))
    }
}

text! {
    ExportPath(named "the absolute path of an exported directory, such as `/archive`") where |path: &str| path == "/" || path.parse::<FilePath>().is_ok();
}

#[record(strum::EnumTryAs)]
pub enum Server {
    Machine(Id<{ Kind::Machine }>),
    Supplier,
    External(ExportLocation),
}
