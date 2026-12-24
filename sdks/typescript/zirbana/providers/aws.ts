// --- [DECLARATIONS] --------------------------------------------------------------------

import {named, written} from "#/values";

/** An existing Amazon S3 bucket. */
function s3(bucket: string, options: Omit<import("#/definition").AwsS3, "bucket"> = {}): {
    readonly "aws.s3": import("#/definition").AwsS3;
} {
    return written({ "aws.s3": { ...options, bucket: bucket } });
}

/** An EC2 instance type in an AWS region. */
function ec2(options: import("#/definition").AwsEc2): {
    readonly "aws.ec2": import("#/definition").AwsEc2;
} {
    return written({ "aws.ec2": { ...options } });
}

/** Amazon RDS for PostgreSQL in an AWS region. Provisioning is unavailable. */
function rds(options: import("#/definition").AwsRds): {
    readonly "aws.rds": import("#/definition").AwsRds;
} {
    return written({ "aws.rds": { ...options } });
}

/** Amazon S3 for app object storage. Provisioning is unavailable. */
function objectStorage(options: import("#/definition").ObjectStorage): {
    readonly "aws.objectStorage": import("#/definition").ObjectStorage;
} {
    return written({ "aws.objectStorage": { ...options } });
}

function vpc(region: string, options: {
    readonly credential?: string | null;
    readonly existing?: string | null;
} = {}): {
    readonly "aws.vpc": {
        readonly credential?: string | null;
        readonly existing?: string | null;
        readonly region: string;
    };
} {
    return written({ "aws.vpc": { ...options, region: region } });
}

/**
 * Provision an EC2 instance in the selected subnet from the specified AMI.
 *
 * @param user The SSH login provided by the selected AMI.
 */
function instance(ami: string, user: import("#/definition").UserName, options: Omit<import("#/definition").AwsLaunch, "ami" | "user"> = {}): {
    readonly "aws.instance": import("#/definition").AwsLaunch;
} {
    return written({ "aws.instance": { ...options, ami: ami, user: user } });
}

/**
 * Amazon Route 53 hosted zone located by its hosted zone ID.
 *
 * @param domain Zone domain, serialized as `zone:<domain>`.
 */
function route53(domain: string, options: Omit<import("#/definition").Route53Zone, "id">): {
    readonly "aws.route53": import("#/definition").Route53Zone;
} {
    return written({ "aws.route53": { ...options, id: named("zone", domain, "aws.route53", "domain") } });
}

export const aws: { readonly s3: typeof s3; readonly ec2: typeof ec2; readonly rds: typeof rds; readonly objectStorage: typeof objectStorage; readonly vpc: typeof vpc; readonly instance: typeof instance; readonly route53: typeof route53 } = { s3, ec2, rds, objectStorage, vpc, instance, route53 };
