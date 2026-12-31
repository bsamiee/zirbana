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
    "CloudSql",
    "Compute",
    "Dns",
    "Filestore",
    "Launch",
    "Location",
    "LocationRegion",
    "LocationZone",
    "SecretManager",
    "Storage",
    "Vpc",
    "cloud_sql",
    "compute",
    "dns",
    "filestore",
    "secret_manager",
    "storage",
    "vpc",
]


class Launch(TypedDict, closed=True):
    """Image and network of a Compute Engine instance to create."""

    image: str
    """The source image resource path for the boot disk."""
    externalIp: NotRequired[bool]
    """Assign a public IPv4 address."""
    network: NotRequired[str]
    """An existing network resource path. Omit when a subnetwork identifies its network."""
    subnetwork: NotRequired[str]
    """An existing subnetwork resource path. Leave it out when a declared subnet lists this machine."""


type Location = LocationRegion | LocationZone
"""Region or zone that keeps the files of a Filestore instance."""


class LocationRegion(TypedDict, closed=True):
    """Keep the files in several zones of a region, such as `europe-west3`."""

    region: str


class LocationZone(TypedDict, closed=True):
    """Keep the files in one zone, such as `europe-west3-a`."""

    zone: str


class Compute(_values.Declaration):
    """A Compute Engine instance in a Google Cloud project and zone. Without `launch`, the plan prices the offering and creates nothing."""

    __slots__ = ()


def compute(
    *,
    project: str,
    zone: str,
    machine_type: str,
    credential: str | None = None,
    launch: Launch | None = None,
) -> Compute:
    """A Compute Engine instance in a Google Cloud project and zone. Without `launch`, the plan prices the offering and creates nothing.

    Args:
        project: The Google Cloud project ID.
        zone: The Compute Engine zone.
        machine_type: The Compute Engine machine type name.
        credential: Credential variable prefix for Google Cloud.
        launch: Image and network of the instance to create.
    """
    return _values.build(
        Compute,
        {"project": project, "zone": zone, "machineType": machine_type, "credential": credential, "launch": launch},
        tag="google.compute",
    )


class Filestore(_values.Declaration):
    """Filestore instance in a Google Cloud project."""

    __slots__ = ()


def filestore(
    *,
    project: str,
    location: Location,
    adopt: str | None = None,
    credential: str | None = None,
    existing: str | None = None,
    iops: int | None = None,
    mark: str | None = None,
    network: str | None = None,
    reserved_range: str | None = None,
    size: zirbana.Size | None = None,
    tier: str | None = None,
) -> Filestore:
    """Filestore instance in a Google Cloud project.

    Args:
        project: The Google Cloud project ID.
        location: Region or zone that keeps the files.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        credential: Credential variable prefix for Google Cloud.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        iops: Provisioned IOPS, for a tier and size that take them. Omit to let the size decide.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        network: An existing network resource path to mount the instance from. Leave it out when a declared network holds the machines that mount it.
        reserved_range: Name of an allocated address range for private services access. Omit to peer the instance with the network directly.
        size: Capacity. Required for a new instance. A larger size grows it.
        tier: Service tier as Google names it, such as `ENTERPRISE`. Omit for the regional tier in a region and the zonal one in a zone.
    """
    return _values.build(
        Filestore,
        {
            "project": project,
            "location": location,
            "adopt": adopt,
            "credential": credential,
            "existing": existing,
            "iops": iops,
            "mark": mark,
            "network": network,
            "reservedRange": reserved_range,
            "size": size,
            "tier": tier,
        },
        tag="google.filestore",
    )


class CloudSql(_values.Declaration):
    """Cloud SQL for PostgreSQL in a Google Cloud project and region. Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files."""

    __slots__ = ()


def cloud_sql(
    *,
    project: str,
    region: str,
    tier: str,
    admits: ListOf[zirbana.Admission] | None = None,
    credential: str | None = None,
) -> CloudSql:
    """Cloud SQL for PostgreSQL in a Google Cloud project and region. Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files.

    Args:
        project: The Google Cloud project ID.
        region: The Google Cloud region.
        tier: The Cloud SQL instance tier.
        admits: Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.
    """
    return _values.build(
        CloudSql,
        {"project": project, "region": region, "tier": tier, "admits": admits, "credential": credential},
        tag="google.cloudSql",
    )


class Vpc(_values.Declaration):
    """Google Cloud VPC network of a project. Each of its subnets states a region."""

    __slots__ = ()


def vpc(project: str, /, *, credential: str | None = None) -> Vpc:
    """Google Cloud VPC network of a project. Each of its subnets states a region."""
    return _values.build(Vpc, {"project": project, "credential": credential}, tag="google.vpc")


class SecretManager(_values.Declaration):
    """A Google Secret Manager version holding a JSON object of string values."""

    __slots__ = ()


def secret_manager(
    secret: str,
    /,
    *,
    credential: str | None = None,
    endpoint: str | None = None,
    version: str | None = None,
) -> SecretManager:
    """A Google Secret Manager version holding a JSON object of string values.

    Args:
        secret: Full secret resource name, such as projects/my-project/secrets/application.
        credential: Credential variable prefix. Omit to allow Google Application Default Credentials.
        endpoint: API endpoint for a regional secret. Omit to use the global endpoint.
        version: Version number or alias. Omit to read latest.
    """
    return _values.build(
        SecretManager,
        {"secret": secret, "credential": credential, "endpoint": endpoint, "version": version},
        tag="google.secretManager",
    )


class Storage(_values.Declaration):
    """Existing Google Cloud Storage bucket."""

    __slots__ = ()


def storage(bucket: str, /, *, credential: str | None = None) -> Storage:
    """Existing Google Cloud Storage bucket.

    Args:
        bucket: Provider-assigned bucket name.
        credential: Credential variable prefix for the bucket's account.
    """
    return _values.build(Storage, {"bucket": bucket, "credential": credential}, tag="google.storage")


class Dns(_values.Declaration):
    """Cloud DNS public managed zone in its Google Cloud project. State its name or ID as `existing` or `adopt` when the project holds several zones of the domain."""

    __slots__ = ()


def dns(
    domain: str,
    /,
    *,
    project: str,
    adopt: str | None = None,
    aliases: ListOf[zirbana.Address] | None = None,
    credential: str | None = None,
    existing: str | None = None,
    mark: str | None = None,
    protect: bool | None = None,
) -> Dns:
    """Cloud DNS public managed zone in its Google Cloud project. State its name or ID as `existing` or `adopt` when the project holds several zones of the domain.

    Args:
        domain: Domain of the zone. The document writes it as `zone:<domain>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return _values.build(
        Dns,
        {
            "id": f"zone:{domain}",
            "project": project,
            "adopt": adopt,
            "aliases": aliases,
            "credential": credential,
            "existing": existing,
            "mark": mark,
            "protect": protect,
        },
        tag="google.dns",
    )
