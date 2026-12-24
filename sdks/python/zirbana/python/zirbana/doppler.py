# --- [DECLARATIONS] ---------------------------------------------------------------------

from typing import Literal

__all__ = ["project"]

def project() -> Literal["doppler.project"]:
    """A Doppler project named for the backend with one config per environment."""
    return "doppler.project"
