use core::fmt;
use core::net::IpAddr;
use core::num::NonZero;

use itertools::Itertools;
use serde::Serialize;
use zirbana_document::Capacity;

use crate::capacity::Hardware;
use crate::{Accounts, Provider, VendorsError, sdk};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Instance {
    pub id: String,
    pub state: String,
    pub running: bool,
    pub region: String,
    pub zone: Option<String>,
    pub size: String,
    #[serde(flatten)]
    pub hardware: Hardware,
    pub public: Vec<IpAddr>,
    pub private: Vec<IpAddr>,
}

impl Instance {
    fn matches(&self, provider: Provider, capacity: &Capacity, size: &str, region: Option<&str>, zone: Option<&str>) -> Result<(), VendorsError> {
        let matches = size.eq_ignore_ascii_case(&self.size) && region.is_none_or(|region| region.eq_ignore_ascii_case(&self.region)) && zone.is_none_or(|zone| self.zone.as_deref() == Some(zone));
        matches.then_some(()).ok_or_else(|| sdk(provider, "match the declared capacity")(format!("declared {capacity}, found {self}")))
    }
}

impl fmt::Display for Instance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}), {} in {}", self.id, self.state, self.size, self.zone.as_ref().unwrap_or(&self.region))?;
        let Hardware { vcpus, memory_bytes, gpus, architectures, read_error } = &self.hardware;
        vcpus.iter().try_for_each(|cpus| write!(f, ", {cpus} vCPUs"))?;
        memory_bytes.iter().try_for_each(|bytes| write!(f, ", {} memory", bytesize::ByteSize(*bytes).display().iec()))?;
        gpus.iter().try_for_each(|gpus| write!(f, ", {gpus} GPUs"))?;
        if !architectures.is_empty() {
            write!(f, ", {}", architectures.iter().format("/"))?;
        }
        read_error.iter().try_for_each(|reason| write!(f, ", hardware unavailable ({reason})"))?;
        [("public", &self.public), ("private", &self.private)]
            .into_iter()
            .filter(|(_, addresses)| !addresses.is_empty())
            .try_for_each(|(kind, addresses)| write!(f, ", {kind} {}", addresses.iter().format(", ")))
    }
}

#[derive(Debug)]
pub struct DropletLaunch {
    pub id: String,
    pub action: Option<NonZero<u64>>,
}

// --- [ERRORS] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum DropletLaunchError {
    #[error(transparent)]
    Rejected(VendorsError),
    #[error(transparent)]
    Unconfirmed(VendorsError),
}

impl From<DropletLaunchError> for VendorsError {
    fn from(error: DropletLaunchError) -> Self {
        match error {
            DropletLaunchError::Rejected(error) | DropletLaunchError::Unconfirmed(error) => error,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts<'_> {
    pub async fn instance(&self, capacity: &Capacity, id: &str) -> Result<Instance, VendorsError> {
        let (instance, provider, size, region, zone) = match capacity {
            Capacity::Ssh(_) => return Err(VendorsError::Capacity { target: capacity.to_string(), reason: "SSH supplies its own address".to_owned() }),
            Capacity::Aws(spec) => (aws::observe(spec, id, self.aws(&spec.region, capacity).await?).await?, Provider::Aws, &spec.instance_type, Some(spec.region.as_str()), None),
            Capacity::Azure(spec) => (azure::observe(spec, id, self.azure(capacity).await?).await?, Provider::Azure, &spec.size, Some(spec.region.as_str()), spec.zone.as_deref()),
            Capacity::Google(spec) => (google::observe(spec, id, self.google(capacity).await?).await?, Provider::Google, &spec.machine_type, None, Some(spec.zone.as_str())),
            Capacity::Digitalocean(spec) =>
                (digitalocean::observe(id, self.token(zirbana_document::digitalocean::CREDENTIAL, capacity)?).await?, Provider::Digitalocean, &spec.size, spec.region.as_deref(), None),
            Capacity::Hostinger(spec) => (hostinger::observe(spec, id, self.token(zirbana_document::hostinger::CREDENTIAL, capacity)?).await?, Provider::Hostinger, &spec.plan, None, None),
        };
        instance.matches(provider, capacity, size, region, zone)?;
        Ok(instance)
    }

    pub async fn droplet_id(&self, name: &str, tag: &str) -> Result<Option<String>, VendorsError> {
        digitalocean::lookup(name, tag, self.token(zirbana_document::digitalocean::CREDENTIAL, name)?).await
    }

    pub async fn create_droplet(&self, name: &str, tag: &str, (region, size, image): (&str, &str, &str), (key, vpc, ipv6): (&str, Option<&str>, bool)) -> Result<DropletLaunch, DropletLaunchError> {
        let token = self.token(zirbana_document::digitalocean::CREDENTIAL, name).map_err(DropletLaunchError::Rejected)?;
        digitalocean::create(name, tag, (region, size, image), (key, vpc, ipv6), token).await
    }

    pub async fn droplet_launch(&self, id: &str, action: NonZero<u64>) -> Result<bool, VendorsError> {
        digitalocean::launch(id, action, self.token(zirbana_document::digitalocean::CREDENTIAL, id)?).await
    }

    pub async fn launched_droplet(&self, capacity: &Capacity, id: &str) -> Result<Option<Instance>, VendorsError> {
        let Capacity::Digitalocean(spec) = capacity else {
            return Err(VendorsError::Capacity { target: capacity.to_string(), reason: "Launching a Droplet requires DigitalOcean capacity".to_owned() });
        };
        let instance = digitalocean::launched(id, self.token(zirbana_document::digitalocean::CREDENTIAL, capacity)?).await?;
        instance.matches(Provider::Digitalocean, capacity, &spec.size, spec.region.as_deref(), None)?;
        Ok((instance.running && !instance.public.is_empty()).then_some(instance))
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod aws;
mod azure;
mod digitalocean;
mod google;
mod hostinger;
