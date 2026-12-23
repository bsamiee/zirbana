// --- [DECLARATIONS] -------------------------------------------------------------------

import {named, written} from "../values.ts";

/** An existing Amazon S3 bucket. */
function s3(bucket: string, options: Omit<import("../definition.ts").AwsS3, "bucket"> = {}): {
    readonly "aws.s3": import("../definition.ts").AwsS3;
} {
    return written({ "aws.s3": { ...options, bucket: bucket } });
}

function ec2(options: import("../definition.ts").AwsEc2): {
    readonly "aws.ec2": import("../definition.ts").AwsEc2;
} {
    return written({ "aws.ec2": { ...options } });
}

function rds(options: import("../definition.ts").AwsRds): {
    readonly "aws.rds": import("../definition.ts").AwsRds;
} {
    return written({ "aws.rds": { ...options } });
}

/** Amazon S3 for app object storage in an AWS region. */
function objectStorage(options: import("../definition.ts").ObjectStorage): {
    readonly "aws.objectStorage": import("../definition.ts").ObjectStorage;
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

/** @param user The SSH login provided by the selected AMI. */
function instance(ami: string, user: import("../definition.ts").UserName, options: Omit<import("../definition.ts").AwsLaunch, "ami" | "user"> = {}): {
    readonly "aws.instance": import("../definition.ts").AwsLaunch;
} {
    return written({ "aws.instance": { ...options, ami: ami, user: user } });
}

/**
 * A Route 53 hosted zone, read by hosted zone ID with the AWS credential.
 *
 * @param domain The identity of the zone, including its domain.
 */
function route53(domain: string, options: Omit<import("../definition.ts").Route53Zone, "id">): {
    readonly "aws.route53": import("../definition.ts").Route53Zone;
} {
    return written({ "aws.route53": { ...options, id: named("zone", domain, "aws.route53", "domain") } });
}

export const aws: { readonly s3: typeof s3; readonly ec2: typeof ec2; readonly rds: typeof rds; readonly objectStorage: typeof objectStorage; readonly vpc: typeof vpc; readonly instance: typeof instance; readonly route53: typeof route53 } = { s3, ec2, rds, objectStorage, vpc, instance, route53 };
