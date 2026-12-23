# --- [DECLARATIONS] --------------------------------------------------------------------

from types import EllipsisType
from zirbana import _generated, _kernel

__all__ = ["cloud_sql", "compute", "dns", "instance", "vpc"]

def compute(*, credential: str | None | EllipsisType = ..., machine_type: str, project: str, zone: str) -> _generated.CapacityGoogleCompute:
    return _kernel.written({"google.compute": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "machineType": machine_type, "project": project, "zone": zone}})

def cloud_sql(*, credential: str | None | EllipsisType = ..., project: str, region: str, tier: str) -> _generated.FormGoogleCloudSql:
    return _kernel.written({"google.cloudSql": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "project": project, "region": region, "tier": tier}})

def vpc(project: str, /, *, credential: str | None | EllipsisType = ..., existing: str | None | EllipsisType = ...) -> _generated.NetworkProviderGoogleVpc:
    return _kernel.written({"google.vpc": {"project": project, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"existing": existing} if not (isinstance(existing, EllipsisType)) else {})}})

def instance(image: str, user: _generated.UserName, /, *, external_ip: bool | None = None, network: str | None | EllipsisType = ..., private: bool | None = None, subnetwork: str | None | EllipsisType = ...) -> _generated.ServerGoogleInstance:
    return _kernel.written({"google.instance": {"image": image, "user": user, **({"externalIp": external_ip} if not (external_ip is None) else {}), **({"network": network} if not (isinstance(network, EllipsisType)) else {}), **({"private": private} if not (private is None) else {}), **({"subnetwork": subnetwork} if not (isinstance(subnetwork, EllipsisType)) else {})}})

def dns(domain: str, /, *, credential: str | None | EllipsisType = ..., managed_zone: str, project: str) -> _generated.ZoneGoogleDns:
    """A Cloud DNS managed zone in its Google Cloud project.

    Args:
        domain: The identity of the zone, including its domain.
        managed_zone: The managed zone name or ID inside the project.
    """
    return _kernel.written({"google.dns": {"id": _generated.ZoneId(_kernel.named("zone", domain, "google.dns", "domain")), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "managedZone": managed_zone, "project": project}})
