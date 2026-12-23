# --- [DECLARATIONS] --------------------------------------------------------------------

from typing import Literal
import zirbana.values

__all__ = ["project"]

def project() -> Literal["doppler.project"]:
    """A Doppler project named for the backend with one config per environment."""
    return zirbana.values.written("doppler.project")
