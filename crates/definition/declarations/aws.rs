// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

use crate::declaration::Body;

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::types! {
    /// Image and network of an EC2 instance to create.
    Launch from serde_json::Value;
    /// Throughput mode of a shared filesystem.
    Throughput;
    Ec2 by ec2;
    Efs by efs;
    Rds by rds;
    ObjectStorage by object_storage;
    Vpc by vpc;
    SecretsManager by secrets_manager;
    S3 by s3;
    Route53 by route53;
}

impl Launch {
    /// - `ami`: The Amazon Machine Image to launch.
    pub fn new(ami: impl Into<String>) -> Self { Self(Body::default().with("ami", ami)) }
    /// Assign a public IPv4 address. Defaults to `true`. With `private: true` on the machine, the subnet decides.
    pub fn public_ip(self, public_ip: impl Into<bool>) -> Self { Self(self.0.with("publicIp", public_ip)) }
    /// IDs of existing security groups. Omit to use the default group of the network.
    pub fn security_groups<Form>(self, security_groups: impl crate::Elements<String, Form>) -> Self { Self(self.0.with_items("securityGroups", security_groups)) }
    /// Name of an existing EC2 key pair to admit beside the engine's own key.
    pub fn ssh_key(self, ssh_key: impl Into<String>) -> Self { Self(self.0.with("sshKey", ssh_key)) }
    /// An existing subnet ID. Leave it out when a declared subnet lists this machine.
    pub fn subnet(self, subnet: impl Into<String>) -> Self { Self(self.0.with("subnet", subnet)) }
}

impl Throughput {
    /// Hold a fixed throughput in MiB per second.
    pub fn provisioned(provisioned: impl Into<i64>) -> Self { Self(Body::default().with("provisioned", provisioned)) }
    /// Follow the load, and pay for each byte read or written.
    pub fn elastic() -> Self { Self(Body::of("elastic")) }
    /// Follow the amount of stored data, with credits for bursts.
    pub fn bursting() -> Self { Self(Body::of("bursting")) }
}

impl Ec2 {
    /// Credential variable prefix for the AWS account.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// Image and network of the instance to create.
    pub fn launch(self, launch: impl Into<Launch>) -> Self { Self(self.0.with("launch", launch)) }
    /// An Availability Zone in that region. Omit it to discover all zone offerings.
    pub fn zone(self, zone: impl Into<String>) -> Self { Self(self.0.with("zone", zone)) }
}

impl Efs {
    crate::origin! {}
    /// Daily backups that AWS keeps and charges for. Omit to leave them to AWS, which makes them for a filesystem in a single `zone`. The `backup` of an environment is separate and writes archives of its own.
    pub fn automatic_backups(self, automatic_backups: impl Into<bool>) -> Self { Self(self.0.with("automaticBackups", automatic_backups)) }
    /// Credential variable prefix for the AWS account.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// IDs of existing security groups, whose rules decide who connects to the filesystem. Leave it out when declared subnets list the machines that mount it.
    pub fn security_groups<Form>(self, security_groups: impl crate::Elements<String, Form>) -> Self { Self(self.0.with_items("securityGroups", security_groups)) }
    /// IDs of existing subnets to mount the filesystem from, one per Availability Zone. Leave it out when declared subnets list the machines that mount it.
    pub fn subnets<Form>(self, subnets: impl crate::Elements<String, Form>) -> Self { Self(self.0.with_items("subnets", subnets)) }
    /// Throughput of the filesystem. Defaults to `elastic`.
    pub fn throughput(self, throughput: impl Into<Throughput>) -> Self { Self(self.0.with("throughput", throughput)) }
    /// An Availability Zone in that region that alone keeps the files. Omit to keep them in several zones.
    pub fn zone(self, zone: impl Into<String>) -> Self { Self(self.0.with("zone", zone)) }
}

impl Rds {
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// IDs of existing security groups, whose rules decide who connects to the server. Include one that admits the computer that applies. Omit to use the default group of the VPC, which admits its own members alone.
    pub fn security_groups<Form>(self, security_groups: impl crate::Elements<String, Form>) -> Self { Self(self.0.with_items("securityGroups", security_groups)) }
}

impl ObjectStorage {
    /// Credential variable prefix for the provider account.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

impl Vpc {
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

impl SecretsManager {
    /// Credential variable prefix. Omit to allow the machine's AWS identity.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// AWS region. Omit to use the region of the active AWS configuration.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", region)) }
    /// Version stage. Omit to read AWSCURRENT.
    pub fn stage(self, stage: impl Into<String>) -> Self { Self(self.0.with("stage", stage)) }
}

impl S3 {
    /// Prefix for this bucket's AWS credentials.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// AWS region. When omitted the AWS SDK resolves the region.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", region)) }
}

impl Route53 {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    crate::origin! {}
    crate::resource_options! {}
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", region)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// An EC2 instance in an AWS region.
///
/// Without `launch`, the plan prices the offering and creates nothing.
///
/// - `instance_type`: The EC2 instance type, such as `c8g.large`.
/// - `region`: The AWS region.
#[track_caller]
pub fn ec2(instance_type: impl Into<String>, region: impl Into<String>) -> Ec2 { Ec2(Body::declared("ec2", Some("aws.ec2"), None).with("instanceType", instance_type).with("region", region)) }

/// Amazon EFS filesystem in an AWS region.
///
/// It grows and shrinks with its files.
///
/// - `region`: The AWS region.
#[track_caller]
pub fn efs(region: impl Into<String>) -> Efs { Efs(Body::declared("efs", Some("aws.efs"), None).with("region", region)) }

/// Amazon RDS for PostgreSQL in an AWS region.
///
/// New servers take the extensions RDS lists for their version, queues and streams from PostgreSQL 19, and require databases without schema files.
///
/// - `region`: The AWS region.
/// - `class`: The RDS database instance class.
#[track_caller]
pub fn rds(region: impl Into<String>, class: impl Into<String>) -> Rds { Rds(Body::declared("rds", Some("aws.rds"), None).with("region", region).with("class", class)) }

/// Amazon S3 for app object storage.
///
/// Provisioning is unavailable.
///
/// - `region`: Provider region for the bucket.
#[track_caller]
pub fn object_storage(region: impl Into<String>) -> ObjectStorage { ObjectStorage(Body::declared("object_storage", Some("aws.objectStorage"), None).with("region", region)) }

/// Amazon VPC in one region.
#[track_caller]
pub fn vpc(region: impl Into<String>) -> Vpc { Vpc(Body::declared("vpc", Some("aws.vpc"), None).with("region", region)) }

/// An AWS Secrets Manager secret holding a JSON object of string values.
///
/// - `secret`: Secret name or ARN.
#[track_caller]
pub fn secrets_manager(secret: impl Into<String>) -> SecretsManager { SecretsManager(Body::declared("secrets_manager", Some("aws.secretsManager"), None).with("secret", secret)) }

/// An existing Amazon S3 bucket.
#[track_caller]
pub fn s3(bucket: impl Into<String>) -> S3 { S3(Body::declared("s3", Some("aws.s3"), None).with("bucket", bucket)) }

/// Amazon Route 53 public hosted zone.
///
/// State its hosted zone ID as `existing` or `adopt` when the account holds several zones of the domain.
///
/// - `domain`: Domain of the zone. The document writes it as `zone:<domain>`.
#[track_caller]
pub fn route53(domain: impl Into<String>) -> Route53 { Route53(Body::declared("route53", Some("aws.route53"), None).with_address("zone", domain)) }
