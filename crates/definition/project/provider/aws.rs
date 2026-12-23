use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::{UserName, VariableName};
use crate::reference::ZoneId;
use crate::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "AwsEc2", description = "An EC2 instance type in an AWS region.")]
pub struct Ec2 {
    #[schemars(description = "The EC2 instance type, such as `c8g.large`.")]
    pub instance_type: String,
    #[schemars(description = "The AWS region to query.")]
    pub region: String,
    #[schemars(description = "An Availability Zone in that region. Omit it to discover all zone offerings.")]
    pub zone: Option<String>,
    #[schemars(description = "Prefix of the credential variables for this account.")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "AwsLaunch", description = "Provision an EC2 instance in the selected subnet from the specified AMI.")]
pub struct Launch {
    pub ami: String,
    #[schemars(description = "An existing subnet ID. Omit when a declared subnet assigns this machine.")]
    pub subnet: Option<String>,
    #[serde(default)]
    pub security_groups: Vec<String>,
    pub ssh_key: Option<String>,
    #[schemars(description = "Assign a public IPv4 address. Omit to inherit the subnet setting.")]
    pub public_ip: Option<bool>,
    #[schemars(description = "The SSH login provided by the selected AMI.")]
    pub user: UserName,
    #[serde(default)]
    pub private: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "AwsRds", description = "Amazon RDS for PostgreSQL in an AWS region.")]
pub struct Rds {
    #[schemars(description = "The AWS region.")]
    pub region: String,
    #[schemars(description = "The RDS database instance class.")]
    pub class: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "AwsObjectStorage", description = "Amazon S3 for app object storage in an AWS region.")]
pub struct ObjectStorage {
    #[schemars(description = "The AWS region.")]
    pub region: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "AwsS3")]
pub struct S3 {
    pub bucket: String,
    #[schemars(description = "AWS region. When omitted the AWS SDK resolves the region.")]
    pub region: Option<String>,
    #[schemars(description = "Prefix for this bucket's AWS credentials.")]
    pub credential: Option<VariableName> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Route53Zone {
    #[schemars(description = "The identity of the zone, including its domain.", transform = Annotation::Identity)]
    pub id: ZoneId,
    #[schemars(description = "The Route 53 hosted zone ID, which distinguishes zones with the same domain.")]
    pub hosted_zone: String,
    #[schemars(description = "The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint.")]
    pub region: Option<String>,
    pub credential: Option<VariableName>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn reserves_bucket_name(name: &str) -> bool {
    ["xn--", "sthree-", "amzn-s3-demo-"].into_iter().any(|prefix| name.starts_with(prefix))
        || ["-s3alias", "--ol-s3", ".mrap", "--x-s3", "--table-s3", "-an"].into_iter().any(|suffix| name.ends_with(suffix))
}
