# --- [DECLARATIONS] ---------------------------------------------------------------------

from typing import cast
import zirbana
import zirbana._values

__all__ = ["project"]

def project() -> zirbana.HostedServiceDopplerProject:
    """A Doppler project named for the backend with one config per environment."""
    return cast(zirbana.HostedServiceDopplerProject, zirbana._values.written("HostedService", {}, tag="doppler.project"))
