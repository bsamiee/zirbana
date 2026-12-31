use core::num::NonZero;
use core::ops::Deref;
use std::path::Path;

use crate::names::{HttpsEndpoint, VariableName, text};
use crate::provider::{AssetOption, BootDiskOption, LaunchTerms, Offering, ProviderAccount, ProviderName, ProviderScope};
use crate::quantities::Size;
use crate::reference::Kind;
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(PartialOrd, Ord)]
#[schemars(rename = "incus.Machine", description = "Virtual machine in an Incus project. Without `launch`, the plan reads its capacity and creates nothing.")]
pub struct Machine {
    pub endpoint: Endpoint,
    pub project: ProviderName,
    pub cpus: Option<NonZero<u32>> = None,
    #[schemars(description = "Memory limit of the VM.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "Storage pool of the machine's independent disks.")]
    pub pool: Option<ProviderName> = None,
    #[schemars(description = "Image and network of the VM to create.")]
    pub launch: Option<Launch> = None,
    pub credential: Option<VariableName> = None,
}

impl Machine {
    pub(crate) fn offering(&self) -> Offering<'_> {
        Offering {
            scope: ProviderScope { placement: self.pool.as_deref(), ..ProviderAccount::Incus { endpoint: &self.endpoint, project: &self.project }.scope(self.credential.as_ref(), None) },
            launch: self.launch.as_ref().map(|_| LaunchTerms { private: Some(true), .. }),
            boot: BootDiskOption::Size,
            assets: &[Kind::Disk, Kind::Snapshot, Kind::Image],
            options: &[AssetOption::StoragePool, AssetOption::Device],
        }
    }
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "incus.Launch", description = "Image and network of an Incus VM to create.")]
pub struct Launch {
    #[schemars(description = "The image fingerprint or alias.")]
    pub image: ProviderName,
    #[schemars(description = "Simple streams server that holds the image. Omit to use an image of the Incus server.")]
    pub remote: Option<crate::names::Endpoint> = None,
    #[schemars(description = "An existing Incus network. Omit to use the network of the profiles.")]
    pub network: Option<ProviderName> = None,
    #[schemars(description = "Incus profiles. Omit to use those of the image, or `default`.")]
    pub profiles: Vec<ProviderName> = Vec::new(),
}

#[record(PartialOrd, Ord, derive_more::From)]
#[schemars(rename = "incus.Endpoint")]
pub enum Endpoint {
    Unix(SocketPath),
    Https(HttpsEndpoint),
}

text! {
    SocketPath(withheld "the path of a Unix socket such as `/var/lib/incus/unix.socket`, from `/`", r"/[^\x00]+");
}

impl Deref for SocketPath {
    type Target = Path;

    fn deref(&self) -> &Path { Path::new(&self.0) }
}
