// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::record! {
    /// Image and network of an EC2 instance to create.
    Launch(
        /// The Amazon Machine Image to launch.
        ami: String,
    ) {
        /// Assign a public IPv4 address. Defaults to `true`. With `private: true` on the machine, the subnet decides.
        public_ip = "publicIp": bool;
        /// IDs of existing security groups. Omit to use the default group of the network.
        security_groups = "securityGroups": [String];
        /// Name of an existing EC2 key pair to admit beside the engine's own key.
        ssh_key = "sshKey": String;
        /// An existing subnet ID. Leave it out when a declared subnet lists this machine.
        subnet: String;
    }
}

crate::declaration::choice! {
    /// Throughput mode of an EFS filesystem.
    Throughput {
        /// Follow the load, and pay for each byte read or written.
        fn elastic = "elastic";
        /// Follow the amount of stored data, with credits for bursts.
        fn bursting = "bursting";
        /// Hold a fixed throughput in MiB per second.
        fn provisioned(provisioned: i64);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

crate::declaration::handle! {
    /// An EC2 instance in an AWS region. Without `launch`, the plan prices the offering and creates nothing.
    pub fn ec2(
        /// The EC2 instance type, such as `c8g.large`.
        instance_type = "instanceType": String,
        /// The AWS region.
        region: String,
    ) -> Ec2 {
        kind { tag: "aws.ec2" }
        options {
            /// Credential variable prefix for the AWS account.
            credential: String;
            /// Image and network of the instance to create.
            launch: Launch;
            /// An Availability Zone in that region. Omit it to discover all zone offerings.
            zone: String;
        }
    }
}

crate::declaration::handle! {
    /// Amazon EFS filesystem in an AWS region. It grows and shrinks with its files.
    pub fn efs(
        /// The AWS region.
        region: String,
    ) -> Efs {
        kind { tag: "aws.efs" }
        options {
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Daily backups that AWS keeps and charges for. Omit to leave them to AWS, which makes them for a filesystem in a single `zone`. The `backup` of an environment is separate and writes archives of its own.
            automatic_backups = "automaticBackups": bool;
            /// Credential variable prefix for the AWS account.
            credential: String;
            /// Native ID of an object to read. The engine uses it and never changes or removes it.
            existing: String;
            /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
            mark: String;
            /// IDs of existing security groups, whose rules decide who connects to the filesystem. Leave it out when declared subnets list the machines that mount it.
            security_groups = "securityGroups": [String];
            /// IDs of existing subnets to mount the filesystem from, one per Availability Zone. Leave it out when declared subnets list the machines that mount it.
            subnets: [String];
            /// Throughput of the filesystem. Defaults to `elastic`.
            throughput: Throughput;
            /// An Availability Zone in that region that alone keeps the files. Omit to keep them in several zones.
            zone: String;
        }
    }
}

crate::declaration::handle! {
    /// Amazon RDS for PostgreSQL in an AWS region. New servers take the extensions RDS lists for their version, queues and streams from PostgreSQL 19, and require databases without schema files.
    pub fn rds(
        /// The AWS region.
        region: String,
        /// The RDS database instance class.
        class: String,
    ) -> Rds {
        kind { tag: "aws.rds" }
        options {
            credential: String;
            /// IDs of existing security groups, whose rules decide who connects to the server. Include one that admits the computer that applies. Omit to use the default group of the VPC, which admits its own members alone.
            security_groups = "securityGroups": [String];
        }
    }
}

crate::declaration::handle! {
    /// Amazon S3 for app object storage. Provisioning is unavailable.
    pub fn object_storage(
        /// Provider region for the bucket.
        region: String,
    ) -> ObjectStorage {
        kind { tag: "aws.objectStorage" }
        options {
            /// Credential variable prefix for the provider account.
            credential: String;
        }
    }
}

crate::declaration::handle! {
    /// Amazon VPC in one region.
    pub fn vpc(region: String) -> Vpc {
        kind { tag: "aws.vpc" }
        options {
            credential: String;
        }
    }
}

crate::declaration::handle! {
    /// An AWS Secrets Manager secret holding a JSON object of string values.
    pub fn secrets_manager(
        /// Secret name or ARN.
        secret: String,
    ) -> SecretsManager {
        kind { tag: "aws.secretsManager" }
        options {
            /// Credential variable prefix. Omit to allow the machine's AWS identity.
            credential: String;
            /// AWS region. Omit to use the region of the active AWS configuration.
            region: String;
            /// Version stage. Omit to read AWSCURRENT.
            stage: String;
        }
    }
}

crate::declaration::handle! {
    /// An existing Amazon S3 bucket.
    pub fn s3(bucket: String) -> S3 {
        kind { tag: "aws.s3" }
        options {
            /// Prefix for this bucket's AWS credentials.
            credential: String;
            /// AWS region. When omitted the AWS SDK resolves the region.
            region: String;
        }
    }
}

crate::declaration::handle! {
    /// Amazon Route 53 public hosted zone. State its hosted zone ID as `existing` or `adopt` when the account holds several zones of the domain.
    pub fn route53(
        /// Domain of the zone. The document writes it as `zone:<domain>`.
        domain = "id": String => address("zone"),
    ) -> Route53 {
        kind { tag: "aws.route53" }
        options {
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            credential: String;
            /// Native ID of an object to read. The engine uses it and never changes or removes it.
            existing: String;
            /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
            mark: String;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
            /// The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint.
            region: String;
        }
    }
}
