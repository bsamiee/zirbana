# --- [DECLARATIONS] ---------------------------------------------------------------------

from collections.abc import MutableSequence
from types import EllipsisType
import zirbana
import zirbana._values

__all__ = ["ec2", "instance", "object_storage", "rds", "route53", "s3", "vpc"]

def s3(bucket: str, /, *, credential: str | None | EllipsisType = ..., region: str | None | EllipsisType = ...) -> zirbana.BucketAwsS3:
    """An existing Amazon S3 bucket.

    Args:
        credential: Prefix for this bucket's AWS credentials.
        region: AWS region. When omitted the AWS SDK resolves the region.
    """
    return zirbana._values.written({"aws.s3": {"bucket": bucket, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"region": region} if not (isinstance(region, EllipsisType)) else {})}})

def ec2(*, credential: str | None | EllipsisType = ..., instance_type: str, region: str, zone: str | None | EllipsisType = ...) -> zirbana.CapacityAwsEc2:
    """An EC2 instance type in an AWS region.

    Args:
        credential: Credential variable prefix for the AWS account.
        instance_type: The EC2 instance type, such as `c8g.large`.
        region: The AWS region to query.
        zone: An Availability Zone in that region. Omit it to discover all zone offerings.
    """
    return zirbana._values.written({"aws.ec2": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "instanceType": instance_type, "region": region, **({"zone": zone} if not (isinstance(zone, EllipsisType)) else {})}})

def rds(*, class_: str, credential: str | None | EllipsisType = ..., region: str) -> zirbana.HostedServiceAwsRds:
    """Amazon RDS for PostgreSQL in an AWS region. Provisioning is unavailable.

    Args:
        class_: The RDS database instance class.
        region: The AWS region.
    """
    return zirbana._values.written({"aws.rds": {"class": class_, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region}})

def object_storage(*, credential: str | None | EllipsisType = ..., region: str) -> zirbana.HostedServiceAwsObjectStorage:
    """Amazon S3 for app object storage. Provisioning is unavailable.

    Args:
        credential: Credential variable prefix for the provider account.
        region: Provider region for the bucket.
    """
    return zirbana._values.written({"aws.objectStorage": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region}})

def vpc(region: str, /, *, credential: str | None | EllipsisType = ..., existing: str | None | EllipsisType = ...) -> zirbana.NetworkProviderAwsVpc:
    return zirbana._values.written({"aws.vpc": {"region": region, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"existing": existing} if not (isinstance(existing, EllipsisType)) else {})}})

def instance(ami: str, user: zirbana.UserName, /, *, private: bool | None = None, public_ip: bool | None | EllipsisType = ..., security_groups: MutableSequence[str] | tuple[str, ...] | None = None, ssh_key: str | None | EllipsisType = ..., subnet: str | None | EllipsisType = ...) -> zirbana.ServerAwsInstance:
    """Provision an EC2 instance in the selected subnet from the specified AMI.

    Args:
        user: The SSH login provided by the selected AMI.
        public_ip: Assign a public IPv4 address. Omit to inherit the subnet setting.
        subnet: An existing subnet ID. Omit when a declared subnet assigns this machine.
    """
    return zirbana._values.written({"aws.instance": {"ami": ami, "user": user, **({"private": private} if not (private is None) else {}), **({"publicIp": public_ip} if not (isinstance(public_ip, EllipsisType)) else {}), **({"securityGroups": security_groups} if not (security_groups is None) else {}), **({"sshKey": ssh_key} if not (isinstance(ssh_key, EllipsisType)) else {}), **({"subnet": subnet} if not (isinstance(subnet, EllipsisType)) else {})}})

def route53(domain: str, /, *, credential: str | None | EllipsisType = ..., hosted_zone: str, region: str | None | EllipsisType = ...) -> zirbana.ZoneAwsRoute53:
    """Amazon Route 53 hosted zone located by its hosted zone ID.

    Args:
        domain: Zone domain, serialized as `zone:<domain>`.
        hosted_zone: The Route 53 hosted zone ID, which distinguishes zones with the same domain.
        region: The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint.
    """
    return zirbana._values.written({"aws.route53": {"id": zirbana.ZoneId(zirbana._values.named("zone", domain, "aws.route53", "domain")), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "hostedZone": hosted_zone, **({"region": region} if not (isinstance(region, EllipsisType)) else {})}})
