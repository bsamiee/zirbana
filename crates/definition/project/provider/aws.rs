use core::num::NonZero;

use crate::names::VariableName;
use crate::provider::{AssetOption, Login, Offering, ProviderLocation, ProviderName, ProviderScope};
use crate::reference::Origin;
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(PartialOrd, Ord)]
#[schemars(rename = "aws.Ec2", description = "An EC2 instance in an AWS region. Without `launch`, the plan prices the offering and creates nothing.")]
pub struct Ec2 {
    #[schemars(description = "The EC2 instance type, such as `c8g.large`.")]
    pub instance_type: ProviderName,
    #[schemars(description = "The AWS region.")]
    pub region: ProviderName,
    #[schemars(description = "An Availability Zone in that region. Omit it to discover all zone offerings.")]
    pub zone: Option<ProviderName> = None,
    #[schemars(description = "Image and network of the instance to create.")]
    pub launch: Option<Launch> = None,
    #[schemars(description = "Credential variable prefix for the AWS account.")]
    pub credential: Option<VariableName> = None,
}

impl Ec2 {
    pub(crate) fn offering(&self) -> Offering<'_> {
        Offering {
            scope: ProviderScope { credential: self.credential.as_ref(), location: ProviderLocation::Aws { region: &self.region, zone: self.zone.as_deref() } },
            launches: self.launch.is_some(),
            login: Login::Stated,
            unattached: self.launch.as_ref().is_some_and(|launch| launch.subnet.is_none()),
            subnet: self.launch.as_ref().and_then(|launch| launch.subnet.as_deref()),
            private: self.launch.as_ref().is_some_and(|launch| launch.public_ip == Some(false)),
            options: &[AssetOption::Device, AssetOption::DiskKind, AssetOption::Interface],
            ..
        }
    }
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "aws.Launch", description = "Image and network of an EC2 instance to create.")]
pub struct Launch {
    #[schemars(description = "The Amazon Machine Image to launch.")]
    pub ami: ProviderName,
    #[schemars(description = "An existing subnet ID. Leave it out when a declared subnet lists this machine.")]
    pub subnet: Option<ProviderName> = None,
    #[schemars(description = "IDs of existing security groups. Omit to use the default group of the network.")]
    pub security_groups: Vec<ProviderName> = Vec::new(),
    #[schemars(description = "Name of an existing EC2 key pair to admit beside the engine's own key.")]
    pub ssh_key: Option<ProviderName> = None,
    #[schemars(description = "Assign a public IPv4 address. Defaults to `true`. With `private: true` on the machine, the subnet decides.")]
    pub public_ip: Option<bool> = None,
}

#[record(PartialOrd, Ord)]
#[schemars(
    rename = "aws.Rds",
    description = "Amazon RDS for PostgreSQL in an AWS region. New servers take the extensions RDS lists for their version, queues and streams from \
        PostgreSQL 19, and require databases without schema files."
)]
pub struct Rds {
    #[schemars(description = "The AWS region.")]
    pub region: ProviderName,
    #[schemars(description = "The RDS database instance class.")]
    pub class: ProviderName,
    #[schemars(description = "IDs of existing security groups, whose rules decide who connects to the server. Include one that admits the computer that applies. \
        Omit to use the default group of the VPC, which admits its own members alone.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub security_groups: Vec<ProviderName> = Vec::new(),
    pub credential: Option<VariableName> = None,
}

#[record]
#[schemars(rename = "aws.Efs", description = "Amazon EFS filesystem in an AWS region. It grows and shrinks with its files.")]
pub struct Efs {
    #[schemars(description = "The AWS region.")]
    pub region: ProviderName,
    #[schemars(description = "An Availability Zone in that region that alone keeps the files. Omit to keep them in several zones.")]
    pub zone: Option<ProviderName> = None,
    #[schemars(description = "Throughput of the filesystem. Defaults to `elastic`.")]
    pub throughput: Throughput = Throughput::Elastic,
    #[schemars(description = "Daily backups that AWS keeps and charges for. Omit to leave them to AWS, which makes them for a filesystem in a single `zone`. \
        The `backup` of an environment is separate and writes archives of its own.")]
    pub automatic_backups: Option<bool> = None,
    #[schemars(description = "IDs of existing subnets to mount the filesystem from, one per Availability Zone. Leave it out when declared subnets list the machines that mount it.")]
    pub subnets: Vec<ProviderName> = Vec::new(),
    #[schemars(description = "IDs of existing security groups, whose rules decide who connects to the filesystem. Leave it out when declared subnets list the machines that mount it.")]
    pub security_groups: Vec<ProviderName> = Vec::new(),
    #[schemars(description = "Credential variable prefix for the AWS account.")]
    pub credential: Option<VariableName> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
}

impl Efs {
    pub(crate) fn scope(&self) -> ProviderScope<'_> { ProviderScope { credential: self.credential.as_ref(), location: ProviderLocation::Aws { region: &self.region, zone: self.zone.as_deref() } } }
}

#[record(Copy)]
#[schemars(rename = "aws.Throughput", description = "Throughput mode of an EFS filesystem.")]
pub enum Throughput {
    #[schemars(description = "Follow the load, and pay for each byte read or written.")]
    Elastic,
    #[schemars(description = "Follow the amount of stored data, with credits for bursts.")]
    Bursting,
    #[schemars(description = "Hold a fixed throughput in MiB per second.")]
    Provisioned(NonZero<u32>),
}

#[record]
#[schemars(rename = "aws.S3")]
pub struct S3 {
    pub bucket: ProviderName,
    #[schemars(description = "AWS region. When omitted the AWS SDK resolves the region.")]
    pub region: Option<ProviderName> = None,
    #[schemars(description = "Prefix for this bucket's AWS credentials.")]
    pub credential: Option<VariableName> = None,
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "aws.Zone")]
pub struct Zone {
    #[schemars(description = "The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint.")]
    pub region: Option<ProviderName> = None,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn reserves_bucket_name(name: &str) -> bool {
    ["xn--", "sthree-", "amzn-s3-demo-"].into_iter().any(|prefix| name.starts_with(prefix))
        || ["-s3alias", "--ol-s3", ".mrap", "--x-s3", "--table-s3", "-an"].into_iter().any(|suffix| name.ends_with(suffix))
}
