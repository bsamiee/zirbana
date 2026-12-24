# --- [DECLARATIONS] ---------------------------------------------------------------------

from collections.abc import MutableSequence
from typing import NotRequired, TypedDict, cast
import zirbana
import zirbana._values

__all__ = ["GoogleCloudSql", "GoogleCompute", "GoogleDnsZone", "GoogleStorage", "cloud_sql", "compute", "dns", "storage", "vpc"]

class GoogleCloudSql(TypedDict):
    """Cloud SQL for PostgreSQL in a Google Cloud project and region. Provisioning is unavailable."""

    credential: NotRequired[str]
    project: str
    """The Google Cloud project ID."""
    region: str
    """The Google Cloud region."""
    tier: str
    """The Cloud SQL instance tier."""

class GoogleCompute(TypedDict):
    """A Compute Engine instance in a Google Cloud project and zone. Without `image`, the plan prices the offering and creates nothing."""

    credential: NotRequired[str]
    """Credential variable prefix for Google Cloud."""
    externalIp: NotRequired[bool]
    image: NotRequired[str]
    """The source image resource path for the boot disk."""
    machineType: str
    """The Compute Engine machine type name."""
    network: NotRequired[str]
    """An existing network resource path. Omit when a subnetwork identifies its network."""
    project: str
    """The Google Cloud project ID."""
    subnetwork: NotRequired[str]
    zone: str
    """The Compute Engine zone."""

class GoogleDnsZone(TypedDict):
    """Cloud DNS managed zone. State the managed zone name or ID in the project as `existing` or `adopt`."""

    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[MutableSequence[zirbana.Address] | tuple[zirbana.Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str]
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    id: str
    """Zone domain, serialized as `zone:<domain>`."""
    project: str
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""

class GoogleStorage(TypedDict):
    """Existing Google Cloud Storage bucket for remote state."""

    bucket: str
    """Globally unique bucket name."""
    credential: NotRequired[str]
    """Credential variable prefix for Google Cloud."""

def compute(*, credential: str | None = None, external_ip: bool | None = None, image: str | None = None, machine_type: str, network: str | None = None, project: str, subnetwork: str | None = None, zone: str) -> zirbana.CapacityGoogleCompute:
    """A Compute Engine instance in a Google Cloud project and zone. Without `image`, the plan prices the offering and creates nothing.

    Args:
        credential: Credential variable prefix for Google Cloud.
        image: The source image resource path for the boot disk.
        machine_type: The Compute Engine machine type name.
        network: An existing network resource path. Omit when a subnetwork identifies its network.
        project: The Google Cloud project ID.
        zone: The Compute Engine zone.
    """
    return cast(zirbana.CapacityGoogleCompute, zirbana._values.build({"builder":"google.compute","kind":"Capacity","tag":"google.compute"}, {"credential": credential, "externalIp": external_ip, "image": image, "machineType": machine_type, "network": network, "project": project, "subnetwork": subnetwork, "zone": zone}))

def cloud_sql(*, credential: str | None = None, project: str, region: str, tier: str) -> zirbana.HostedServiceGoogleCloudSql:
    """Cloud SQL for PostgreSQL in a Google Cloud project and region. Provisioning is unavailable.

    Args:
        project: The Google Cloud project ID.
        region: The Google Cloud region.
        tier: The Cloud SQL instance tier.
    """
    return cast(zirbana.HostedServiceGoogleCloudSql, zirbana._values.build({"builder":"google.cloudSql","kind":"HostedService","tag":"google.cloudSql"}, {"credential": credential, "project": project, "region": region, "tier": tier}))

def vpc(project: str, /, *, credential: str | None = None) -> zirbana.NetworkProviderGoogleVpc:
    return cast(zirbana.NetworkProviderGoogleVpc, zirbana._values.build({"builder":"google.vpc","kind":"NetworkProvider","tag":"google.vpc","arguments":["project"]}, {"project": project, "credential": credential}))

def storage(bucket: str, /, *, credential: str | None = None) -> zirbana.StoreGoogleStorage:
    """Existing Google Cloud Storage bucket for remote state. State and backups on it are unavailable.

    Args:
        bucket: Globally unique bucket name.
        credential: Credential variable prefix for Google Cloud.
    """
    return cast(zirbana.StoreGoogleStorage, zirbana._values.build({"builder":"google.storage","kind":"Store","tag":"google.storage","arguments":["bucket"]}, {"bucket": bucket, "credential": credential}))

def dns(domain: str, /, *, adopt: str | None = None, aliases: MutableSequence[zirbana.Address] | tuple[zirbana.Address, ...] | None = None, credential: str | None = None, existing: str | None = None, project: str, protect: bool | None = None) -> zirbana.ZoneGoogleDns:
    """A Cloud DNS managed zone in its Google Cloud project.

    Args:
        domain: Zone domain, serialized as `zone:<domain>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    """
    return cast(zirbana.ZoneGoogleDns, zirbana._values.build({"builder":"google.dns","kind":"Zone","tag":"google.dns","arguments":["id"],"identity":["id","zone"]}, {"id": domain, "adopt": adopt, "aliases": aliases, "credential": credential, "existing": existing, "project": project, "protect": protect}))
