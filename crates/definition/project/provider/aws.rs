use crate::machine::{AssetOption, Login, Offering, ProviderLocation, ProviderScope};
use crate::names::VariableName;
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(PartialOrd, Ord)]
#[schemars(rename = "aws.Ec2", description = "An EC2 instance in an AWS region. Without `ami`, the plan prices the offering and creates nothing.")]
pub struct Ec2 {
    #[schemars(description = "The EC2 instance type, such as `c8g.large`.")]
    pub instance_type: String,
    #[schemars(description = "The AWS region.")]
    pub region: String,
    #[schemars(description = "An Availability Zone in that region. Omit it to discover all zone offerings.")]
    pub zone: Option<String> = None,
    #[schemars(description = "The Amazon Machine Image to launch.")]
    pub ami: Option<String> = None,
    #[schemars(description = "An existing subnet ID. Omit when a declared subnet assigns this machine.")]
    pub subnet: Option<String> = None,
    pub security_groups: Vec<String> = Vec::new(),
    pub ssh_key: Option<String> = None,
    #[schemars(description = "Assign a public IPv4 address. Omit to inherit the subnet setting.")]
    pub public_ip: Option<bool> = None,
    #[schemars(description = "Credential variable prefix for the AWS account.")]
    pub credential: Option<VariableName> = None,
}

impl Ec2 {
    pub(crate) fn offering(&self) -> Offering<'_> {
        Offering {
            scope: ProviderScope { credential: self.credential.as_ref(), location: ProviderLocation::Aws { region: &self.region, zone: self.zone.as_deref() } },
            launches: self.ami.is_some(),
            login: Login::Stated,
            unattached: self.subnet.is_none(),
            private: self.public_ip == Some(false),
            options: &[AssetOption::Device, AssetOption::Interface],
            ..
        }
    }
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "aws.Rds", description = "Amazon RDS for PostgreSQL in an AWS region. Provisioning is unavailable.")]
pub struct Rds {
    #[schemars(description = "The AWS region.")]
    pub region: String,
    #[schemars(description = "The RDS database instance class.")]
    pub class: String,
    pub credential: Option<VariableName> = None,
}

#[record]
#[schemars(rename = "aws.S3")]
pub struct S3 {
    pub bucket: String,
    #[schemars(description = "AWS region. When omitted the AWS SDK resolves the region.")]
    pub region: Option<String> = None,
    #[schemars(description = "Prefix for this bucket's AWS credentials.")]
    pub credential: Option<VariableName> = None,
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "aws.Zone")]
pub struct Zone {
    #[schemars(description = "The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint.")]
    pub region: Option<String> = None,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn reserves_bucket_name(name: &str) -> bool {
    ["xn--", "sthree-", "amzn-s3-demo-"].into_iter().any(|prefix| name.starts_with(prefix))
        || ["-s3alias", "--ol-s3", ".mrap", "--x-s3", "--table-s3", "-an"].into_iter().any(|suffix| name.ends_with(suffix))
}
