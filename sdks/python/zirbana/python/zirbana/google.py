# --- [DECLARATIONS] --------------------------------------------------------------------

from types import EllipsisType
from zirbana import definition
import zirbana.values

__all__ = ["cloud_sql", "compute", "dns", "instance", "vpc"]

def compute(*, credential: str | None | EllipsisType = ..., machine_type: str, project: str, zone: str) -> definition.CapacityGoogleCompute:
    return zirbana.values.written({"google.compute": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "machineType": machine_type, "project": project, "zone": zone}})

def cloud_sql(*, credential: str | None | EllipsisType = ..., project: str, region: str, tier: str) -> definition.FormGoogleCloudSql:
    return zirbana.values.written({"google.cloudSql": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "project": project, "region": region, "tier": tier}})

def vpc(project: str, /, *, credential: str | None | EllipsisType = ..., existing: str | None | EllipsisType = ...) -> definition.NetworkProviderGoogleVpc:
    return zirbana.values.written({"google.vpc": {"project": project, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"existing": existing} if not (isinstance(existing, EllipsisType)) else {})}})

def instance(image: str, user: definition.UserName, /, *, external_ip: bool | None = None, network: str | None | EllipsisType = ..., private: bool | None = None, subnetwork: str | None | EllipsisType = ...) -> definition.ServerGoogleInstance:
    return zirbana.values.written({"google.instance": {"image": image, "user": user, **({"externalIp": external_ip} if not (external_ip is None) else {}), **({"network": network} if not (isinstance(network, EllipsisType)) else {}), **({"private": private} if not (private is None) else {}), **({"subnetwork": subnetwork} if not (isinstance(subnetwork, EllipsisType)) else {})}})

def dns(domain: str, /, *, credential: str | None | EllipsisType = ..., managed_zone: str, project: str) -> definition.ZoneGoogleDns:
    """A Cloud DNS managed zone in its Google Cloud project.

    Args:
        domain: The identity of the zone, including its domain.
        managed_zone: The managed zone name or ID inside the project.
    """
    return zirbana.values.written({"google.dns": {"id": definition.ZoneId(zirbana.values.named("zone", domain, "google.dns", "domain")), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "managedZone": managed_zone, "project": project}})
