# --- [DECLARATIONS] --------------------------------------------------------------------

from zirbana import _generated, _kernel

__all__ = ["cloud_sql", "compute", "dns"]

def compute(*, machine_type: str, project: str, zone: str) -> _generated.CapacityGoogleCompute:
    return _kernel.written({"google.compute": {"machineType": machine_type, "project": project, "zone": zone}})

def cloud_sql(*, project: str, region: str, tier: str) -> _generated.FormGoogleCloudSql:
    return _kernel.written({"google.cloudSql": {"project": project, "region": region, "tier": tier}})

def dns(domain: str, /, *, managed_zone: str, project: str) -> _generated.ZoneGoogleDns:
    """A Cloud DNS managed zone in its Google Cloud project.

    Args:
        domain: The identity of the zone, including its domain.
        managed_zone: The managed zone name or ID inside the project.
    """
    return _kernel.written({"google.dns": {"id": _generated.ZoneId(_kernel.named("zone", domain, "google.dns", "domain")), "managedZone": managed_zone, "project": project}})
