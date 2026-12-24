# --- [DECLARATIONS] ---------------------------------------------------------------------

from collections.abc import MutableSequence
from typing import NotRequired, TypedDict, cast
import zirbana
import zirbana._values

__all__ = ["AwsEc2", "AwsRds", "AwsS3", "Route53Zone", "ec2", "object_storage", "rds", "route53", "s3", "vpc"]

class AwsEc2(TypedDict):
    """An EC2 instance in an AWS region. Without `ami`, the plan prices the offering and creates nothing."""

    ami: NotRequired[str]
    """The Amazon Machine Image to launch."""
    credential: NotRequired[str]
    """Credential variable prefix for the AWS account."""
    instanceType: str
    """The EC2 instance type, such as `c8g.large`."""
    publicIp: NotRequired[bool]
    """Assign a public IPv4 address. Omit to inherit the subnet setting."""
    region: str
    """The AWS region."""
    securityGroups: NotRequired[MutableSequence[str] | tuple[str, ...]]
    sshKey: NotRequired[str]
    subnet: NotRequired[str]
    """An existing subnet ID. Omit when a declared subnet assigns this machine."""
    zone: NotRequired[str]
    """An Availability Zone in that region. Omit it to discover all zone offerings."""

type _AwsRdsClass = str
type _AwsRdsCredential = str
type _AwsRdsRegion = str
AwsRds = TypedDict("AwsRds", {"class": _AwsRdsClass, "credential": NotRequired[_AwsRdsCredential], "region": _AwsRdsRegion})
"""Amazon RDS for PostgreSQL in an AWS region. Provisioning is unavailable."""

class AwsS3(TypedDict):
    bucket: str
    credential: NotRequired[str]
    """Prefix for this bucket's AWS credentials."""
    region: NotRequired[str]
    """AWS region. When omitted the AWS SDK resolves the region."""

class Route53Zone(TypedDict):
    """Route 53 hosted zone. State its hosted zone ID as `existing` or `adopt`, as an account can hold several zones of one domain."""

    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[MutableSequence[zirbana.Address] | tuple[zirbana.Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str]
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    id: str
    """Zone domain, serialized as `zone:<domain>`."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    region: NotRequired[str]
    """The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint."""

def ec2(*, ami: str | None = None, credential: str | None = None, instance_type: str, public_ip: bool | None = None, region: str, security_groups: MutableSequence[str] | tuple[str, ...] | None = None, ssh_key: str | None = None, subnet: str | None = None, zone: str | None = None) -> zirbana.CapacityAwsEc2:
    """An EC2 instance in an AWS region. Without `ami`, the plan prices the offering and creates nothing.

    Args:
        ami: The Amazon Machine Image to launch.
        credential: Credential variable prefix for the AWS account.
        instance_type: The EC2 instance type, such as `c8g.large`.
        public_ip: Assign a public IPv4 address. Omit to inherit the subnet setting.
        region: The AWS region.
        subnet: An existing subnet ID. Omit when a declared subnet assigns this machine.
        zone: An Availability Zone in that region. Omit it to discover all zone offerings.
    """
    return cast(zirbana.CapacityAwsEc2, zirbana._values.build({"builder":"aws.ec2","kind":"Capacity","tag":"aws.ec2"}, {"ami": ami, "credential": credential, "instanceType": instance_type, "publicIp": public_ip, "region": region, "securityGroups": security_groups, "sshKey": ssh_key, "subnet": subnet, "zone": zone}))

def rds(*, class_: str, credential: str | None = None, region: str) -> zirbana.HostedServiceAwsRds:
    """Amazon RDS for PostgreSQL in an AWS region. Provisioning is unavailable.

    Args:
        class_: The RDS database instance class.
        region: The AWS region.
    """
    return cast(zirbana.HostedServiceAwsRds, zirbana._values.build({"builder":"aws.rds","kind":"HostedService","tag":"aws.rds"}, {"class": class_, "credential": credential, "region": region}))

def object_storage(*, credential: str | None = None, region: str) -> zirbana.HostedServiceAwsObjectStorage:
    """Amazon S3 for app object storage. Provisioning is unavailable.

    Args:
        credential: Credential variable prefix for the provider account.
        region: Provider region for the bucket.
    """
    return cast(zirbana.HostedServiceAwsObjectStorage, zirbana._values.build({"builder":"aws.objectStorage","kind":"HostedService","tag":"aws.objectStorage"}, {"credential": credential, "region": region}))

def vpc(region: str, /, *, credential: str | None = None) -> zirbana.NetworkProviderAwsVpc:
    return cast(zirbana.NetworkProviderAwsVpc, zirbana._values.build({"builder":"aws.vpc","kind":"NetworkProvider","tag":"aws.vpc","arguments":["region"]}, {"region": region, "credential": credential}))

def s3(bucket: str, /, *, credential: str | None = None, region: str | None = None) -> zirbana.StoreAwsS3:
    """An existing Amazon S3 bucket.

    Args:
        credential: Prefix for this bucket's AWS credentials.
        region: AWS region. When omitted the AWS SDK resolves the region.
    """
    return cast(zirbana.StoreAwsS3, zirbana._values.build({"builder":"aws.s3","kind":"Store","tag":"aws.s3","arguments":["bucket"]}, {"bucket": bucket, "credential": credential, "region": region}))

def route53(domain: str, /, *, adopt: str | None = None, aliases: MutableSequence[zirbana.Address] | tuple[zirbana.Address, ...] | None = None, credential: str | None = None, existing: str | None = None, protect: bool | None = None, region: str | None = None) -> zirbana.ZoneAwsRoute53:
    """Amazon Route 53 hosted zone.

    Args:
        domain: Zone domain, serialized as `zone:<domain>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
        region: The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint.
    """
    return cast(zirbana.ZoneAwsRoute53, zirbana._values.build({"builder":"aws.route53","kind":"Zone","tag":"aws.route53","arguments":["id"],"identity":["id","zone"]}, {"id": domain, "adopt": adopt, "aliases": aliases, "credential": credential, "existing": existing, "protect": protect, "region": region}))
