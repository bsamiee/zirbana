"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from typing import TypedDict
from zirbana._values import Declaration, build
import zirbana

lazy from typing import NotRequired
lazy from zirbana._lists import ListOf

__all__ = [
    "CloudSql",
    "Compute",
    "Dns",
    "Launch",
    "SecretManager",
    "Storage",
    "Vpc",
    "cloud_sql",
    "compute",
    "dns",
    "secret_manager",
    "storage",
    "vpc",
]



class Launch(TypedDict):
    """Image and network of a Compute Engine instance to create."""

    externalIp: NotRequired[bool]
    """Assign a public IPv4 address."""
    image: str
    """The source image resource path for the boot disk."""
    network: NotRequired[str]
    """An existing network resource path. Omit when a subnetwork identifies its network."""
    subnetwork: NotRequired[str]
    """An existing subnetwork resource path. Leave it out when a declared subnet lists this machine."""


class Compute(Declaration):
    """A Compute Engine instance in a Google Cloud project and zone. Without `launch`, the plan prices the offering and creates nothing."""

    __slots__ = ()



def compute(
    *,
    machine_type: str,
    project: str,
    zone: str,
    credential: str | None = None,
    launch: Launch | None = None,
) -> Compute:
    """A Compute Engine instance in a Google Cloud project and zone. Without `launch`, the plan prices the offering and creates nothing.

    Args:
        machine_type: The Compute Engine machine type name.
        project: The Google Cloud project ID.
        zone: The Compute Engine zone.
        credential: Credential variable prefix for Google Cloud.
        launch: Image and network of the instance to create.
    """
    return build(
        Compute,
        {"machineType": machine_type, "project": project, "zone": zone, "credential": credential, "launch": launch},
        tag="google.compute",
    )


class CloudSql(Declaration):
    """Cloud SQL for PostgreSQL in a Google Cloud project and region. New servers require databases without extensions, schema files, queues or streams."""

    __slots__ = ()



def cloud_sql(
    *,
    project: str,
    region: str,
    tier: str,
    admits: ListOf[zirbana.Admission] | None = None,
    credential: str | None = None,
) -> CloudSql:
    """Cloud SQL for PostgreSQL in a Google Cloud project and region. New servers require databases without extensions, schema files, queues or streams.

    Args:
        project: The Google Cloud project ID.
        region: The Google Cloud region.
        tier: The Cloud SQL instance tier.
        admits: Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.
    """
    return build(
        CloudSql,
        {"project": project, "region": region, "tier": tier, "admits": admits, "credential": credential},
        tag="google.cloudSql",
    )


class Vpc(Declaration):
    """Google Cloud VPC network of a project. Each of its subnets states a region."""

    __slots__ = ()



def vpc(project: str, /, *, credential: str | None = None) -> Vpc:
    """Google Cloud VPC network of a project. Each of its subnets states a region."""
    return build(Vpc, {"project": project, "credential": credential}, tag="google.vpc")


class SecretManager(Declaration):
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
    return build(
        SecretManager,
        {"secret": secret, "credential": credential, "endpoint": endpoint, "version": version},
        tag="google.secretManager",
    )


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
    return build(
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
