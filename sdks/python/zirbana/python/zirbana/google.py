# --- [DECLARATIONS] ---------------------------------------------------------------------

from types import EllipsisType
import zirbana
import zirbana._values

__all__ = ["cloud_sql", "compute", "dns", "instance", "vpc"]

def compute(*, credential: str | None | EllipsisType = ..., machine_type: str, project: str, zone: str) -> zirbana.CapacityGoogleCompute:
    """A Compute Engine machine type in a Google Cloud project and zone.

    Args:
        credential: Credential variable prefix for Google Cloud.
        machine_type: The Compute Engine machine type name.
        project: The Google Cloud project ID.
        zone: The Compute Engine zone to query.
    """
    return zirbana._values.written({"google.compute": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "machineType": machine_type, "project": project, "zone": zone}})

def cloud_sql(*, credential: str | None | EllipsisType = ..., project: str, region: str, tier: str) -> zirbana.HostedServiceGoogleCloudSql:
    """Cloud SQL for PostgreSQL in a Google Cloud project and region. Provisioning is unavailable.

    Args:
        project: The Google Cloud project ID.
        region: The Google Cloud region.
        tier: The Cloud SQL instance tier.
    """
    return zirbana._values.written({"google.cloudSql": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "project": project, "region": region, "tier": tier}})

def vpc(project: str, /, *, credential: str | None | EllipsisType = ..., existing: str | None | EllipsisType = ...) -> zirbana.NetworkProviderGoogleVpc:
    return zirbana._values.written({"google.vpc": {"project": project, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"existing": existing} if not (isinstance(existing, EllipsisType)) else {})}})

def instance(image: str, user: zirbana.UserName, /, *, external_ip: bool | None = None, network: str | None | EllipsisType = ..., private: bool | None = None, subnetwork: str | None | EllipsisType = ...) -> zirbana.ServerGoogleInstance:
    """Provision a Compute Engine instance and boot disk on a selected network.

    Args:
        image: The source image resource path for the boot disk.
        user: The SSH user enrolled through instance metadata.
        network: An existing network resource path. Omit when a subnetwork identifies its network.
    """
    return zirbana._values.written({"google.instance": {"image": image, "user": user, **({"externalIp": external_ip} if not (external_ip is None) else {}), **({"network": network} if not (isinstance(network, EllipsisType)) else {}), **({"private": private} if not (private is None) else {}), **({"subnetwork": subnetwork} if not (isinstance(subnetwork, EllipsisType)) else {})}})

def dns(domain: str, /, *, credential: str | None | EllipsisType = ..., managed_zone: str, project: str) -> zirbana.ZoneGoogleDns:
    """A Cloud DNS managed zone in its Google Cloud project.

    Args:
        domain: Zone domain, serialized as `zone:<domain>`.
        managed_zone: The managed zone name or ID inside the project.
    """
    return zirbana._values.written({"google.dns": {"id": zirbana.ZoneId(zirbana._values.named("zone", domain, "google.dns", "domain")), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "managedZone": managed_zone, "project": project}})
