// --- [DECLARATIONS] --------------------------------------------------------------------

import {build} from "#/values";

/** An EC2 instance in an AWS region. Without `ami`, the plan prices the offering and creates nothing. */
export type AwsEc2 = {
    /** The Amazon Machine Image to launch. */
    readonly ami?: string;
    /** Credential variable prefix for the AWS account. */
    readonly credential?: string;
    /** The EC2 instance type, such as `c8g.large`. */
    readonly instanceType: string;
    /** Assign a public IPv4 address. Omit to inherit the subnet setting. */
    readonly publicIp?: boolean;
    /** The AWS region. */
    readonly region: string;
    readonly securityGroups?: ReadonlyArray<string>;
    readonly sshKey?: string;
    /** An existing subnet ID. Omit when a declared subnet assigns this machine. */
    readonly subnet?: string;
    /** An Availability Zone in that region. Omit it to discover all zone offerings. */
    readonly zone?: string;
};

/** Amazon RDS for PostgreSQL in an AWS region. Provisioning is unavailable. */
export type AwsRds = {
    /** The RDS database instance class. */
    readonly class: string;
    readonly credential?: string;
    /** The AWS region. */
    readonly region: string;
};

export type AwsS3 = {
    readonly bucket: string;
    /** Prefix for this bucket's AWS credentials. */
    readonly credential?: string;
    /** AWS region. When omitted the AWS SDK resolves the region. */
    readonly region?: string;
};

/** Route 53 hosted zone. State its hosted zone ID as `existing` or `adopt`, as an account can hold several zones of one domain. */
export type Route53Zone = {
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<import("#/definition").Address>;
    readonly credential?: string;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Zone domain, serialized as `zone:<domain>`. */
    readonly id: `zone:${string}`;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint. */
    readonly region?: string;
};

/** An EC2 instance in an AWS region. Without `ami`, the plan prices the offering and creates nothing. */
function ec2(options: AwsEc2): {
    readonly "aws.ec2": AwsEc2;
};
function ec2(...stated: unknown[]): unknown {
    return build({"builder":"aws.ec2","kind":"Capacity","tag":"aws.ec2"}, stated);
}

/** Amazon RDS for PostgreSQL in an AWS region. Provisioning is unavailable. */
function rds(options: AwsRds): {
    readonly "aws.rds": AwsRds;
};
function rds(...stated: unknown[]): unknown {
    return build({"builder":"aws.rds","kind":"HostedService","tag":"aws.rds"}, stated);
}

/** Amazon S3 for app object storage. Provisioning is unavailable. */
function objectStorage(options: import("#/definition").ObjectStorage): {
    readonly "aws.objectStorage": import("#/definition").ObjectStorage;
};
function objectStorage(...stated: unknown[]): unknown {
    return build({"builder":"aws.objectStorage","kind":"HostedService","tag":"aws.objectStorage"}, stated);
}

function vpc(region: string, options?: {
    readonly credential?: string;
}): {
    readonly "aws.vpc": {
        readonly credential?: string;
        readonly region: string;
    };
};
function vpc(...stated: unknown[]): unknown {
    return build({"builder":"aws.vpc","kind":"NetworkProvider","tag":"aws.vpc","arguments":["region"]}, stated);
}

/** An existing Amazon S3 bucket. */
function s3(bucket: string, options?: Omit<AwsS3, "bucket">): {
    readonly "aws.s3": AwsS3;
};
function s3(...stated: unknown[]): unknown {
    return build({"builder":"aws.s3","kind":"Store","tag":"aws.s3","arguments":["bucket"]}, stated);
}

/**
 * Amazon Route 53 hosted zone.
 *
 * @param domain Zone domain, serialized as `zone:<domain>`.
 */
function route53(domain: string, options?: Omit<Route53Zone, "id">): {
    readonly "aws.route53": Route53Zone;
};
function route53(...stated: unknown[]): unknown {
    return build({"builder":"aws.route53","kind":"Zone","tag":"aws.route53","arguments":["id"],"identity":["id","zone"]}, stated);
}

export const aws: { readonly ec2: typeof ec2; readonly rds: typeof rds; readonly objectStorage: typeof objectStorage; readonly vpc: typeof vpc; readonly s3: typeof s3; readonly route53: typeof route53 } = { ec2, rds, objectStorage, vpc, s3, route53 };
