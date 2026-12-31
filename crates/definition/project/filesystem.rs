use core::str::FromStr;

use schemars::JsonSchema;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use url::Host;

use crate::errors::InvalidValue;
use crate::file::FilePath;
use crate::names::text;
use crate::provider::{ProviderScope, aws, azure, google};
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
    pub const fn origin(&self) -> &Origin {
        match self {
            Self::AwsEfs(aws::Efs { origin, .. }) | Self::AzureFiles(azure::Files { origin, .. }) | Self::GoogleFilestore(google::Filestore { origin, .. }) => origin,
            Self::Nfs { .. } | Self::NfsExport { .. } => &Origin::Create,
        }
    }

    pub fn provider_scope(&self) -> Option<ProviderScope<'_>> {
        match self {
            Self::AwsEfs(filesystem) => Some(filesystem.scope()),
            Self::AzureFiles(share) => Some(share.scope()),
            Self::GoogleFilestore(instance) => Some(instance.scope()),
            Self::Nfs { .. } | Self::NfsExport { .. } => None,
        }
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

crate::Rewrite! { ExportPath }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Server<'environment> {
    Machine(&'environment Id<{ Kind::Machine }>),
    Supplier(ProviderScope<'environment>),
    External(&'environment ExportLocation),
}
