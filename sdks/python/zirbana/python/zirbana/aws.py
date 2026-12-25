"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from zirbana._values import Declaration, build
import zirbana

lazy from zirbana._lists import ListOf

__all__ = [
    "Ec2",
    "ObjectStorage",
    "Rds",
    "Route53",
    "S3",
    "Vpc",
    "ec2",
    "object_storage",
    "rds",
    "route53",
    "s3",
    "vpc",
]



class Ec2(Declaration):
    """An EC2 instance in an AWS region. Without `ami`, the plan prices the offering and creates nothing."""

    __slots__ = ()


def ec2(
    *,
    instance_type: str,
    region: str,
    ami: str | None = None,
    credential: str | None = None,
    public_ip: bool | None = None,
    security_groups: ListOf[str] | None = None,
    ssh_key: str | None = None,
    subnet: str | None = None,
    zone: str | None = None,
) -> Ec2:
    """An EC2 instance in an AWS region. Without `ami`, the plan prices the offering and creates nothing.

    Args:
        instance_type: The EC2 instance type, such as `c8g.large`.
        region: The AWS region.
        ami: The Amazon Machine Image to launch.
        credential: Credential variable prefix for the AWS account.
        public_ip: Assign a public IPv4 address. Omit to inherit the subnet setting.
        subnet: An existing subnet ID. Omit when a declared subnet assigns this machine.
        zone: An Availability Zone in that region. Omit it to discover all zone offerings.
    """
    return build(
        Ec2,
        {
            "instanceType": instance_type,
            "region": region,
            "ami": ami,
            "credential": credential,
            "publicIp": public_ip,
            "securityGroups": security_groups,
            "sshKey": ssh_key,
            "subnet": subnet,
            "zone": zone,
        },
        tag="aws.ec2",
    )


class Rds(Declaration):
    """Amazon RDS for PostgreSQL in an AWS region. Provisioning is unavailable."""

    __slots__ = ()


def rds(*, class_: str, region: str, credential: str | None = None) -> Rds:
    """Amazon RDS for PostgreSQL in an AWS region. Provisioning is unavailable.

    Args:
        class_: The RDS database instance class.
        region: The AWS region.
    """
    return build(Rds, {"class": class_, "region": region, "credential": credential}, tag="aws.rds")


class ObjectStorage(Declaration):
    """Amazon S3 for app object storage. Provisioning is unavailable."""

    __slots__ = ()


def object_storage(*, region: str, credential: str | None = None) -> ObjectStorage:
    """Amazon S3 for app object storage. Provisioning is unavailable.

    Args:
        region: Provider region for the bucket.
        credential: Credential variable prefix for the provider account.
    """
    return build(ObjectStorage, {"region": region, "credential": credential}, tag="aws.objectStorage")


class Vpc(Declaration):
    """Declaration that `aws.vpc()` makes."""

    __slots__ = ()


def vpc(region: str, /, *, credential: str | None = None) -> Vpc:
    """Declaration that `aws.vpc()` makes."""
    return build(Vpc, {"region": region, "credential": credential}, tag="aws.vpc")


class S3(Declaration):
    """An existing Amazon S3 bucket."""

    __slots__ = ()


def s3(bucket: str, /, *, credential: str | None = None, region: str | None = None) -> S3:
    """An existing Amazon S3 bucket.

    Args:
        credential: Prefix for this bucket's AWS credentials.
        region: AWS region. When omitted the AWS SDK resolves the region.
    """
    return build(S3, {"bucket": bucket, "credential": credential, "region": region}, tag="aws.s3")


class Route53(Declaration):
    """Amazon Route 53 hosted zone. State its hosted zone ID as `existing` or `adopt`, as an account can hold several zones of one domain."""

    __slots__ = ()


def route53(
    domain: str,
    /,
    *,
    adopt: str | None = None,
    aliases: ListOf[zirbana.Address] | None = None,
    credential: str | None = None,
    existing: str | None = None,
    protect: bool | None = None,
    region: str | None = None,
) -> Route53:
    """Amazon Route 53 hosted zone. State its hosted zone ID as `existing` or `adopt`, as an account can hold several zones of one domain.

    Args:
        domain: Domain of the zone. The document writes it as `zone:<domain>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        region: The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint.
    """
    return build(
        Route53,
        {
            "id": f"zone:{domain}",
            "adopt": adopt,
            "aliases": aliases,
            "credential": credential,
            "existing": existing,
            "protect": protect,
            "region": region,
        },
        tag="aws.route53",
    )
