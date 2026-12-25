"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from zirbana._values import Declaration, build
import zirbana

lazy from zirbana._lists import ListOf

__all__ = ["CloudSql", "Compute", "Dns", "Storage", "Vpc", "cloud_sql", "compute", "dns", "storage", "vpc"]



class Compute(Declaration):
    """A Compute Engine instance in a Google Cloud project and zone. Without `image`, the plan prices the offering and creates nothing."""

    __slots__ = ()


def compute(
    *,
    machine_type: str,
    project: str,
    zone: str,
    credential: str | None = None,
    external_ip: bool | None = None,
    image: str | None = None,
    network: str | None = None,
    subnetwork: str | None = None,
) -> Compute:
    """A Compute Engine instance in a Google Cloud project and zone. Without `image`, the plan prices the offering and creates nothing.

    Args:
        machine_type: The Compute Engine machine type name.
        project: The Google Cloud project ID.
        zone: The Compute Engine zone.
        credential: Credential variable prefix for Google Cloud.
        image: The source image resource path for the boot disk.
        network: An existing network resource path. Omit when a subnetwork identifies its network.
    """
    return build(
        Compute,
        {
            "machineType": machine_type,
            "project": project,
            "zone": zone,
            "credential": credential,
            "externalIp": external_ip,
            "image": image,
            "network": network,
            "subnetwork": subnetwork,
        },
        tag="google.compute",
    )


class CloudSql(Declaration):
    """Cloud SQL for PostgreSQL in a Google Cloud project and region. Provisioning is unavailable."""

    __slots__ = ()


def cloud_sql(*, project: str, region: str, tier: str, credential: str | None = None) -> CloudSql:
    """Cloud SQL for PostgreSQL in a Google Cloud project and region. Provisioning is unavailable.

    Args:
        project: The Google Cloud project ID.
        region: The Google Cloud region.
        tier: The Cloud SQL instance tier.
    """
    return build(
        CloudSql,
        {"project": project, "region": region, "tier": tier, "credential": credential},
        tag="google.cloudSql",
    )


class Vpc(Declaration):
    """Declaration that `google.vpc()` makes."""

    __slots__ = ()


def vpc(project: str, /, *, credential: str | None = None) -> Vpc:
    """Declaration that `google.vpc()` makes."""
    return build(Vpc, {"project": project, "credential": credential}, tag="google.vpc")


class Storage(Declaration):
    """Existing Google Cloud Storage bucket."""

    __slots__ = ()


def storage(bucket: str, /, *, credential: str | None = None) -> Storage:
    """Existing Google Cloud Storage bucket.

    Args:
        bucket: Provider-assigned bucket name.
        credential: Credential variable prefix for the bucket's account.
    """
    return build(Storage, {"bucket": bucket, "credential": credential}, tag="google.storage")


class Dns(Declaration):
    """Cloud DNS managed zone in its Google Cloud project. State the managed zone name or ID as `existing` or `adopt`."""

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
    protect: bool | None = None,
) -> Dns:
    """Cloud DNS managed zone in its Google Cloud project. State the managed zone name or ID as `existing` or `adopt`.

    Args:
        domain: Domain of the zone. The document writes it as `zone:<domain>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return build(
        Dns,
        {
            "id": f"zone:{domain}",
            "project": project,
            "adopt": adopt,
            "aliases": aliases,
            "credential": credential,
            "existing": existing,
            "protect": protect,
        },
        tag="google.dns",
    )
