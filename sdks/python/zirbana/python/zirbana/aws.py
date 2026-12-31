"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from zirbana import _values
lazy import zirbana
lazy from zirbana._lists import ListOf
lazy from collections.abc import Mapping
lazy from string.templatelib import Template
lazy from typing import Any, Literal, NotRequired, overload, TypedDict

__all__ = [
    "Ec2",
    "Efs",
    "Launch",
    "ObjectStorage",
    "Rds",
    "Route53",
    "S3",
    "SecretsManager",
    "Throughput",
    "ThroughputProvisioned",
    "Vpc",
    "ec2",
    "efs",
    "object_storage",
    "rds",
    "route53",
    "s3",
    "secrets_manager",
    "vpc",
]


class Launch(TypedDict, closed=True):
    """Image and network of an EC2 instance to create."""

    ami: str
    """The Amazon Machine Image to launch."""
    publicIp: NotRequired[bool]
    """Assign a public IPv4 address. Defaults to `True`. With `private: true` on the machine, the subnet decides."""
    securityGroups: NotRequired[ListOf[str]]
    """IDs of existing security groups. Omit to use the default group of the network."""
    sshKey: NotRequired[str]
    """Name of an existing EC2 key pair to admit beside the engine's own key."""
    subnet: NotRequired[str]
    """An existing subnet ID. Leave it out when a declared subnet lists this machine."""


type Throughput = Literal["elastic", "bursting"] | ThroughputProvisioned
"""Throughput mode of an EFS filesystem."""


class ThroughputProvisioned(TypedDict, closed=True):
    """Hold a fixed throughput in MiB per second."""

    provisioned: int


class Ec2(_values.Declaration):
    """An EC2 instance in an AWS region. Without `launch`, the plan prices the offering and creates nothing."""

    __slots__ = ()


def ec2(
    *,
    instance_type: str,
    region: str,
    credential: str | None = None,
    launch: Launch | None = None,
    zone: str | None = None,
) -> Ec2:
    """An EC2 instance in an AWS region. Without `launch`, the plan prices the offering and creates nothing.

    Args:
        instance_type: The EC2 instance type, such as `c8g.large`.
        region: The AWS region.
        credential: Credential variable prefix for the AWS account.
        launch: Image and network of the instance to create.
        zone: An Availability Zone in that region. Omit it to discover all zone offerings.
    """
    return _values.build(
        Ec2,
        {"instanceType": instance_type, "region": region, "credential": credential, "launch": launch, "zone": zone},
        tag="aws.ec2",
    )


class Efs(_values.Declaration):
    """Amazon EFS filesystem in an AWS region. It grows and shrinks with its files."""

    __slots__ = ()


def efs(
    *,
    region: str,
    adopt: str | None = None,
    automatic_backups: bool | None = None,
    credential: str | None = None,
    existing: str | None = None,
    mark: str | None = None,
    security_groups: ListOf[str] | None = None,
    subnets: ListOf[str] | None = None,
    throughput: Throughput | None = None,
    zone: str | None = None,
) -> Efs:
    """Amazon EFS filesystem in an AWS region. It grows and shrinks with its files.

    Args:
        region: The AWS region.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        automatic_backups: Daily backups that AWS keeps and charges for. Omit to leave them to AWS, which makes them for a filesystem in a single `zone`. The `backup` of an environment is separate and writes archives of its own.
        credential: Credential variable prefix for the AWS account.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        security_groups: IDs of existing security groups, whose rules decide who connects to the filesystem. Leave it out when declared subnets list the machines that mount it.
        subnets: IDs of existing subnets to mount the filesystem from, one per Availability Zone. Leave it out when declared subnets list the machines that mount it.
        throughput: Throughput of the filesystem. Defaults to `elastic`.
        zone: An Availability Zone in that region that alone keeps the files. Omit to keep them in several zones.
    """
    return _values.build(
        Efs,
        {
            "region": region,
            "adopt": adopt,
            "automaticBackups": automatic_backups,
            "credential": credential,
            "existing": existing,
            "mark": mark,
            "securityGroups": security_groups,
            "subnets": subnets,
            "throughput": throughput,
            "zone": zone,
        },
        tag="aws.efs",
    )


class Rds(_values.Declaration):
    """Amazon RDS for PostgreSQL in an AWS region. New servers take the extensions RDS lists for their version, queues and streams from PostgreSQL 19, and require databases without schema files."""

    __slots__ = ()


def rds(*, region: str, class_: str, credential: str | None = None, security_groups: ListOf[str] | None = None) -> Rds:
    """Amazon RDS for PostgreSQL in an AWS region. New servers take the extensions RDS lists for their version, queues and streams from PostgreSQL 19, and require databases without schema files.

    Args:
        region: The AWS region.
        class_: The RDS database instance class.
        security_groups: IDs of existing security groups, whose rules decide who connects to the server. Include one that admits the computer that applies. Omit to use the default group of the VPC, which admits its own members alone.
    """
    return _values.build(
        Rds,
        {"region": region, "class": class_, "credential": credential, "securityGroups": security_groups},
        tag="aws.rds",
    )


class ObjectStorage(_values.Declaration):
    """Amazon S3 for app object storage. Provisioning is unavailable."""

    __slots__ = ()


def object_storage(*, region: str, credential: str | None = None) -> ObjectStorage:
    """Amazon S3 for app object storage. Provisioning is unavailable.

    Args:
        region: Provider region for the bucket.
        credential: Credential variable prefix for the provider account.
    """
    return _values.build(ObjectStorage, {"region": region, "credential": credential}, tag="aws.objectStorage")


class Vpc(_values.Declaration):
    """Amazon VPC in one region."""

    __slots__ = ()


def vpc(region: str, /, *, credential: str | None = None) -> Vpc:
    """Amazon VPC in one region."""
    return _values.build(Vpc, {"region": region, "credential": credential}, tag="aws.vpc")


class SecretsManager(_values.Declaration):
    """An AWS Secrets Manager secret holding a JSON object of string values."""

    __slots__ = ()


def secrets_manager(
    secret: str,
    /,
    *,
    credential: str | None = None,
    region: str | None = None,
    stage: str | None = None,
) -> SecretsManager:
    """An AWS Secrets Manager secret holding a JSON object of string values.

    Args:
        secret: Secret name or ARN.
        credential: Credential variable prefix. Omit to allow the machine's AWS identity.
        region: AWS region. Omit to use the region of the active AWS configuration.
        stage: Version stage. Omit to read AWSCURRENT.
    """
    return _values.build(
        SecretsManager,
        {"secret": secret, "credential": credential, "region": region, "stage": stage},
        tag="aws.secretsManager",
    )


class S3(_values.Declaration):
    """An existing Amazon S3 bucket."""

    __slots__ = ()


def s3(bucket: str, /, *, credential: str | None = None, region: str | None = None) -> S3:
    """An existing Amazon S3 bucket.

    Args:
        credential: Prefix for this bucket's AWS credentials.
        region: AWS region. When omitted the AWS SDK resolves the region.
    """
    return _values.build(S3, {"bucket": bucket, "credential": credential, "region": region}, tag="aws.s3")


class Route53(_values.Declaration):
    """Amazon Route 53 public hosted zone. State its hosted zone ID as `existing` or `adopt` when the account holds several zones of the domain."""

    __slots__ = ()


def route53(
    domain: str,
    /,
    *,
    adopt: str | None = None,
    aliases: ListOf[zirbana.Address] | None = None,
    credential: str | None = None,
    existing: str | None = None,
    mark: str | None = None,
    protect: bool | None = None,
    region: str | None = None,
) -> Route53:
    """Amazon Route 53 public hosted zone. State its hosted zone ID as `existing` or `adopt` when the account holds several zones of the domain.

    Args:
        domain: Domain of the zone. The document writes it as `zone:<domain>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        region: The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint.
    """
    return _values.build(
        Route53,
        {
            "id": f"zone:{domain}",
            "adopt": adopt,
            "aliases": aliases,
            "credential": credential,
            "existing": existing,
            "mark": mark,
            "protect": protect,
            "region": region,
        },
        tag="aws.route53",
    )
