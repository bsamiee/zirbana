# --- [DECLARATIONS] --------------------------------------------------------------------

from collections.abc import Sequence
from types import EllipsisType
from zirbana import _generated, _kernel

__all__ = ["ec2", "instance", "object_storage", "rds", "route53", "s3", "vpc"]

def s3(bucket: str, /, *, credential: str | None | EllipsisType = ..., region: str | None | EllipsisType = ...) -> _generated.BucketAwsS3:
    """An existing Amazon S3 bucket.

    Args:
        credential: Prefix for this bucket's AWS credentials.
        region: AWS region. When omitted the AWS SDK resolves the region.
    """
    return _kernel.written({"aws.s3": {"bucket": bucket, **({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {}), **({"region": None if region is None else region} if not (isinstance(region, EllipsisType)) else {})}})

def ec2(*, credential: str | None | EllipsisType = ..., instance_type: str, region: str, zone: str | None | EllipsisType = ...) -> _generated.CapacityAwsEc2:
    return _kernel.written({"aws.ec2": {**({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {}), "instanceType": instance_type, "region": region, **({"zone": None if zone is None else zone} if not (isinstance(zone, EllipsisType)) else {})}})

def rds(*, class_: str, credential: str | None | EllipsisType = ..., region: str) -> _generated.FormAwsRds:
    return _kernel.written({"aws.rds": {"class": class_, **({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region}})

def object_storage(*, credential: str | None | EllipsisType = ..., region: str) -> _generated.FormAwsObjectStorage:
    return _kernel.written({"aws.objectStorage": {**({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region}})

def vpc(region: str, /, *, credential: str | None | EllipsisType = ..., existing: str | None | EllipsisType = ...) -> _generated.NetworkProviderAwsVpc:
    return _kernel.written({"aws.vpc": {"region": region, **({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {}), **({"existing": None if existing is None else existing} if not (isinstance(existing, EllipsisType)) else {})}})

def instance(ami: str, user: _generated.UserName, /, *, private: bool | None = None, public_ip: bool | None | EllipsisType = ..., security_groups: Sequence[str] | None = None, ssh_key: str | None | EllipsisType = ..., subnet: str | None | EllipsisType = ...) -> _generated.ServerAwsInstance:
    return _kernel.written({"aws.instance": {"ami": ami, "user": user, **({"private": private} if not (private is None) else {}), **({"publicIp": None if public_ip is None else public_ip} if not (isinstance(public_ip, EllipsisType)) else {}), **({"securityGroups": security_groups} if not (security_groups is None) else {}), **({"sshKey": None if ssh_key is None else ssh_key} if not (isinstance(ssh_key, EllipsisType)) else {}), **({"subnet": None if subnet is None else subnet} if not (isinstance(subnet, EllipsisType)) else {})}})

def route53(domain: str, /, *, credential: str | None | EllipsisType = ..., hosted_zone: str, region: str | None | EllipsisType = ...) -> _generated.ZoneAwsRoute53:
    """A Route 53 hosted zone, read by hosted zone ID with the AWS credential.

    Args:
        domain: The identity of the zone, including its domain.
        hosted_zone: The Route 53 hosted zone ID, which distinguishes zones with the same domain.
        region: The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint.
    """
    return _kernel.written({"aws.route53": {"id": _generated.ZoneId(_kernel.named("zone", domain, "aws.route53", "domain")), **({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {}), "hostedZone": hosted_zone, **({"region": None if region is None else region} if not (isinstance(region, EllipsisType)) else {})}})
