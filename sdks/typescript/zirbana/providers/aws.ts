// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import type * as definition from "#definition";
import { build } from "#values";
import type * as values from "#values";

/** Image and network of an EC2 instance to create. */
export type Launch = {
    /** The Amazon Machine Image to launch. */
    readonly ami: string;
    /** Assign a public IPv4 address. Defaults to `true`. With `private: true` on the machine, the subnet decides. */
    readonly publicIp?: boolean;
    /** IDs of existing security groups. Omit to use the default group of the network. */
    readonly securityGroups?: ReadonlyArray<string>;
    /** Name of an existing EC2 key pair to admit beside the engine's own key. */
    readonly sshKey?: string;
    /** An existing subnet ID. Leave it out when a declared subnet lists this machine. */
    readonly subnet?: string;
};

/** Throughput mode of a shared filesystem. */
export type Throughput = { readonly provisioned: number } | "elastic" | "bursting";

export type Ec2Options = {
    /** The EC2 instance type, such as `c8g.large`. */
    readonly instanceType: string;
    /** The AWS region. */
    readonly region: string;
    /** Credential variable prefix for the AWS account. */
    readonly credential?: string;
    /** Image and network of the instance to create. */
    readonly launch?: Launch;
    /** An Availability Zone in that region. Omit it to discover all zone offerings. */
    readonly zone?: string;
};

/** An EC2 instance in an AWS region. Without `launch`, the plan prices the offering and creates nothing. */
export interface Ec2 extends values.Declared<"aws.ec2"> {}

/** An EC2 instance in an AWS region. Without `launch`, the plan prices the offering and creates nothing. */
function ec2(options: Ec2Options): Ec2;
function ec2(...stated: unknown[]): unknown {
    return build({"builder":"aws.ec2","kind":"Capacity","tag":"aws.ec2"}, stated);
}

export type EfsOptions = {
    /** The AWS region. */
    readonly region: string;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Daily backups that AWS keeps and charges for. Omit to leave them to AWS, which makes them for a filesystem in a single `zone`. The `backup` of an environment is separate and writes archives of its own. */
    readonly automaticBackups?: boolean;
    /** Credential variable prefix for the AWS account. */
    readonly credential?: string;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** IDs of existing security groups, whose rules decide who connects to the filesystem. Leave it out when declared subnets list the machines that mount it. */
    readonly securityGroups?: ReadonlyArray<string>;
    /** IDs of existing subnets to mount the filesystem from, one per Availability Zone. Leave it out when declared subnets list the machines that mount it. */
    readonly subnets?: ReadonlyArray<string>;
    /** Throughput of the filesystem. Defaults to `elastic`. */
    readonly throughput?: Throughput;
    /** An Availability Zone in that region that alone keeps the files. Omit to keep them in several zones. */
    readonly zone?: string;
};

/** Amazon EFS filesystem in an AWS region. It grows and shrinks with its files. */
export interface Efs extends values.Declared<"aws.efs"> {}

/** Amazon EFS filesystem in an AWS region. It grows and shrinks with its files. */
function efs(options: EfsOptions): Efs;
function efs(...stated: unknown[]): unknown {
    return build({"builder":"aws.efs","kind":"FilesystemSource","tag":"aws.efs"}, stated);
}

export type RdsOptions = {
    /** The AWS region. */
    readonly region: string;
    /** The RDS database instance class. */
    readonly class: string;
    readonly credential?: string;
    /** IDs of existing security groups, whose rules decide who connects to the server. Include one that admits the computer that applies. Omit to use the default group of the VPC, which admits its own members alone. */
    readonly securityGroups?: ReadonlyArray<string>;
};

/** Amazon RDS for PostgreSQL in an AWS region. New servers take the extensions RDS lists for their version, queues and streams from PostgreSQL 19, and require databases without schema files. */
export interface Rds extends values.Declared<"aws.rds"> {}

/** Amazon RDS for PostgreSQL in an AWS region. New servers take the extensions RDS lists for their version, queues and streams from PostgreSQL 19, and require databases without schema files. */
function rds(options: RdsOptions): Rds;
function rds(...stated: unknown[]): unknown {
    return build({"builder":"aws.rds","kind":"HostedService","tag":"aws.rds"}, stated);
}

export type ObjectStorageOptions = {
    /** Provider region for the bucket. */
    readonly region: string;
    /** Credential variable prefix for the provider account. */
    readonly credential?: string;
};

/** Amazon S3 for app object storage. Provisioning is unavailable. */
export interface ObjectStorage extends values.Declared<"aws.objectStorage"> {}

/** Amazon S3 for app object storage. Provisioning is unavailable. */
function objectStorage(options: ObjectStorageOptions): ObjectStorage;
function objectStorage(...stated: unknown[]): unknown {
    return build({"builder":"aws.objectStorage","kind":"HostedService","tag":"aws.objectStorage"}, stated);
}

export type VpcOptions = { readonly credential?: string };

/** Amazon VPC in one region. */
export interface Vpc extends values.Declared<"aws.vpc"> {}

/** Amazon VPC in one region. */
function vpc(region: string, options?: VpcOptions): Vpc;
function vpc(...stated: unknown[]): unknown {
    return build({"arguments":["region"],"builder":"aws.vpc","kind":"NetworkProvider","tag":"aws.vpc"}, stated);
}

export type SecretsManagerOptions = {
    /** Credential variable prefix. Omit to allow the machine's AWS identity. */
    readonly credential?: string;
    /** AWS region. Omit to use the region of the active AWS configuration. */
    readonly region?: string;
    /** Version stage. Omit to read AWSCURRENT. */
    readonly stage?: string;
};

/** An AWS Secrets Manager secret holding a JSON object of string values. */
export interface SecretsManager extends values.Declared<"aws.secretsManager"> {}

/**
 * An AWS Secrets Manager secret holding a JSON object of string values.
 *
 * @param secret Secret name or ARN.
 */
function secretsManager(secret: string, options?: SecretsManagerOptions): SecretsManager;
function secretsManager(...stated: unknown[]): unknown {
    return build({"arguments":["secret"],"builder":"aws.secretsManager","kind":"SecretSource","tag":"aws.secretsManager"}, stated);
}

export type S3Options = {
    /** Prefix for this bucket's AWS credentials. */
    readonly credential?: string;
    /** AWS region. When omitted the AWS SDK resolves the region. */
    readonly region?: string;
};

/** An existing Amazon S3 bucket. */
export interface S3 extends values.Declared<"aws.s3"> {}

/** An existing Amazon S3 bucket. */
function s3(bucket: string, options?: S3Options): S3;
function s3(...stated: unknown[]): unknown {
    return build({"arguments":["bucket"],"builder":"aws.s3","kind":"Store","tag":"aws.s3"}, stated);
}

export type Route53Options = {
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<definition.Address>;
    readonly credential?: string;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint. */
    readonly region?: string;
};

/** Amazon Route 53 public hosted zone. State its hosted zone ID as `existing` or `adopt` when the account holds several zones of the domain. */
export interface Route53 extends values.Declared<"aws.route53"> {}

/**
 * Amazon Route 53 public hosted zone. State its hosted zone ID as `existing` or `adopt` when the account holds several zones of the domain.
 *
 * @param domain Domain of the zone. The document writes it as `zone:<domain>`.
 */
function route53(domain: string, options?: Route53Options): Route53;
function route53(...stated: unknown[]): unknown {
    return build({"arguments":["id"],"builder":"aws.route53","identity":["id","zone"],"kind":"Zone","tag":"aws.route53"}, stated);
}

export const aws = { ec2, efs, rds, objectStorage, vpc, secretsManager, s3, route53 };
