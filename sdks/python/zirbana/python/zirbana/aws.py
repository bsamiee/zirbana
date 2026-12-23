# --- [DECLARATIONS] --------------------------------------------------------------------

from collections.abc import Sequence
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
    return zirbana._values.written({"aws.ec2": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "instanceType": instance_type, "region": region, **({"zone": zone} if not (isinstance(zone, EllipsisType)) else {})}})

def rds(*, class_: str, credential: str | None | EllipsisType = ..., region: str) -> zirbana.FormAwsRds:
    return zirbana._values.written({"aws.rds": {"class": class_, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region}})

def object_storage(*, credential: str | None | EllipsisType = ..., region: str) -> zirbana.FormAwsObjectStorage:
    """Amazon S3 for app object storage in an AWS region.

    Args:
        credential: Prefix of the credential variables for this account.
        region: The provider's name of the region.
    """
    return zirbana._values.written({"aws.objectStorage": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region}})

def vpc(region: str, /, *, credential: str | None | EllipsisType = ..., existing: str | None | EllipsisType = ...) -> zirbana.NetworkProviderAwsVpc:
    return zirbana._values.written({"aws.vpc": {"region": region, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"existing": existing} if not (isinstance(existing, EllipsisType)) else {})}})

def instance(ami: str, user: zirbana.UserName, /, *, private: bool | None = None, public_ip: bool | None | EllipsisType = ..., security_groups: Sequence[str] | None = None, ssh_key: str | None | EllipsisType = ..., subnet: str | None | EllipsisType = ...) -> zirbana.ServerAwsInstance:
    return zirbana._values.written({"aws.instance": {"ami": ami, "user": user, **({"private": private} if not (private is None) else {}), **({"publicIp": public_ip} if not (isinstance(public_ip, EllipsisType)) else {}), **({"securityGroups": security_groups} if not (security_groups is None) else {}), **({"sshKey": ssh_key} if not (isinstance(ssh_key, EllipsisType)) else {}), **({"subnet": subnet} if not (isinstance(subnet, EllipsisType)) else {})}})

def route53(domain: str, /, *, credential: str | None | EllipsisType = ..., hosted_zone: str, region: str | None | EllipsisType = ...) -> zirbana.ZoneAwsRoute53:
    """A Route 53 hosted zone, read by hosted zone ID with the AWS credential.

    Args:
        domain: The identity of the zone, including its domain.
        hosted_zone: The Route 53 hosted zone ID, which distinguishes zones with the same domain.
        region: The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint.
    """
    return zirbana._values.written({"aws.route53": {"id": zirbana.ZoneId(zirbana._values.named("zone", domain, "aws.route53", "domain")), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "hostedZone": hosted_zone, **({"region": region} if not (isinstance(region, EllipsisType)) else {})}})
