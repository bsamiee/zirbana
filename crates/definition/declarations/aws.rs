// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::record! {
    /// Image and network of an EC2 instance to create.
    Launch;
}

impl Launch {
    /// The Amazon Machine Image to launch.
    pub fn ami(self, ami: impl Into<String>) -> Self { Self(self.0.with("ami", crate::declaration::Content::text(ami))) }

    /// Assign a public IPv4 address. Defaults to `true`. With `private: true` on the machine, the subnet decides.
    pub fn public_ip(self, public_ip: bool) -> Self { Self(self.0.with("publicIp", crate::declaration::Content::flag(public_ip))) }

    /// IDs of existing security groups. Omit to use the default group of the network.
    pub fn security_groups(self, security_groups: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("securityGroups", security_groups.into_iter().map(|item| crate::declaration::Content::text(item)))) }

    /// Name of an existing EC2 key pair to admit beside the engine's own key.
    pub fn ssh_key(self, ssh_key: impl Into<String>) -> Self { Self(self.0.with("sshKey", crate::declaration::Content::text(ssh_key))) }

    /// An existing subnet ID. Leave it out when a declared subnet lists this machine.
    pub fn subnet(self, subnet: impl Into<String>) -> Self { Self(self.0.with("subnet", crate::declaration::Content::text(subnet))) }
}

crate::declaration::handle! {
    /// An EC2 instance in an AWS region. Without `launch`, the plan prices the offering and creates nothing.
    Ec2 = crate::declaration::Kind { builder: "ec2", tag: Some("aws.ec2"), identity: None, shared: None, segment: None, child: None };
}

impl Ec2 {
    /// Credential variable prefix for the AWS account.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// The EC2 instance type, such as `c8g.large`.
    pub fn instance_type(self, instance_type: impl Into<String>) -> Self { Self(self.0.with("instanceType", crate::declaration::Content::text(instance_type))) }

    /// Image and network of the instance to create.
    pub fn launch(self, launch: impl Into<Launch>) -> Self { Self(self.0.with("launch", Launch::into_content(launch.into()))) }

    /// The AWS region.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", crate::declaration::Content::text(region))) }

    /// An Availability Zone in that region. Omit it to discover all zone offerings.
    pub fn zone(self, zone: impl Into<String>) -> Self { Self(self.0.with("zone", crate::declaration::Content::text(zone))) }
}

crate::declaration::handle! {
    /// Amazon RDS for PostgreSQL in an AWS region. New servers take the extensions RDS lists for their version, and require databases without schema files, queues or streams.
    Rds = crate::declaration::Kind { builder: "rds", tag: Some("aws.rds"), identity: None, shared: None, segment: None, child: None };
}

impl Rds {
    /// The RDS database instance class.
    pub fn class(self, class: impl Into<String>) -> Self { Self(self.0.with("class", crate::declaration::Content::text(class))) }

    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// The AWS region.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", crate::declaration::Content::text(region))) }

    /// IDs of existing security groups, whose rules decide who connects to the server. Include one that admits the computer that applies. Omit to use the default group of the VPC, which admits its own members alone.
    pub fn security_groups(self, security_groups: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("securityGroups", security_groups.into_iter().map(|item| crate::declaration::Content::text(item)))) }
}

crate::declaration::handle! {
    /// Amazon S3 for app object storage. Provisioning is unavailable.
    ObjectStorage = crate::declaration::Kind { builder: "objectStorage", tag: Some("aws.objectStorage"), identity: None, shared: None, segment: None, child: None };
}

impl ObjectStorage {
    /// Credential variable prefix for the provider account.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// Provider region for the bucket.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", crate::declaration::Content::text(region))) }
}

crate::declaration::handle! {
    /// Amazon VPC in one region.
    Vpc = crate::declaration::Kind { builder: "vpc", tag: Some("aws.vpc"), identity: None, shared: None, segment: None, child: None };
}

impl Vpc {
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }
}

crate::declaration::handle! {
    /// An AWS Secrets Manager secret holding a JSON object of string values.
    SecretsManager = crate::declaration::Kind { builder: "secretsManager", tag: Some("aws.secretsManager"), identity: None, shared: None, segment: None, child: None };
}

impl SecretsManager {
    /// Credential variable prefix. Omit to allow the machine's AWS identity.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// AWS region. Omit to use the region of the active AWS configuration.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", crate::declaration::Content::text(region))) }

    /// Version stage. Omit to read AWSCURRENT.
    pub fn stage(self, stage: impl Into<String>) -> Self { Self(self.0.with("stage", crate::declaration::Content::text(stage))) }
}

crate::declaration::handle! {
    /// An existing Amazon S3 bucket.
    S3 = crate::declaration::Kind { builder: "s3", tag: Some("aws.s3"), identity: None, shared: None, segment: None, child: None };
}

impl S3 {
    /// Prefix for this bucket's AWS credentials.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// AWS region. When omitted the AWS SDK resolves the region.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", crate::declaration::Content::text(region))) }
}

crate::declaration::handle! {
    /// Amazon Route 53 public hosted zone. State its hosted zone ID as `existing` or `adopt` when the account holds several zones of the domain.
    Route53 = crate::declaration::Kind { builder: "route53", tag: Some("aws.route53"), identity: Some("id"), shared: None, segment: None, child: None };
}

impl Route53 {
    /// Native ID of an existing object to take over. The engine then manages it as one it created.
    pub fn adopt(self, adopt: impl Into<String>) -> Self { Self(self.0.with("adopt", crate::declaration::Content::text(adopt))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| crate::declaration::Content::text(item)))) }

    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// Native ID of an object to read. The engine uses it and never changes or removes it.
    pub fn existing(self, existing: impl Into<String>) -> Self { Self(self.0.with("existing", crate::declaration::Content::text(existing))) }

    /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
    pub fn mark(self, mark: impl Into<String>) -> Self { Self(self.0.with("mark", crate::declaration::Content::text(mark))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", crate::declaration::Content::flag(protect))) }

    /// The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", crate::declaration::Content::text(region))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// An EC2 instance in an AWS region. Without `launch`, the plan prices the offering and creates nothing.
#[track_caller]
pub fn ec2() -> Ec2 { Ec2(crate::declaration::Declaration::new(&Ec2::KIND)) }

/// Amazon RDS for PostgreSQL in an AWS region. New servers take the extensions RDS lists for their version, and require databases without schema files, queues or streams.
#[track_caller]
pub fn rds() -> Rds { Rds(crate::declaration::Declaration::new(&Rds::KIND)) }

/// Amazon S3 for app object storage. Provisioning is unavailable.
#[track_caller]
pub fn object_storage() -> ObjectStorage { ObjectStorage(crate::declaration::Declaration::new(&ObjectStorage::KIND)) }

/// Amazon VPC in one region.
#[track_caller]
pub fn vpc(region: impl Into<String>) -> Vpc { Vpc(crate::declaration::Declaration::new(&Vpc::KIND).with("region", crate::declaration::Content::text(region))) }

/// An AWS Secrets Manager secret holding a JSON object of string values.
#[track_caller]
pub fn secrets_manager(secret: impl Into<String>) -> SecretsManager { SecretsManager(crate::declaration::Declaration::new(&SecretsManager::KIND).with("secret", crate::declaration::Content::text(secret))) }

/// An existing Amazon S3 bucket.
#[track_caller]
pub fn s3(bucket: impl Into<String>) -> S3 { S3(crate::declaration::Declaration::new(&S3::KIND).with("bucket", crate::declaration::Content::text(bucket))) }

/// Amazon Route 53 public hosted zone. State its hosted zone ID as `existing` or `adopt` when the account holds several zones of the domain.
#[track_caller]
pub fn route53(domain: impl Into<String>) -> Route53 { Route53(crate::declaration::Declaration::new(&Route53::KIND).with("id", crate::declaration::Content::address("zone", domain))) }
