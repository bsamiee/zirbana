# --- [DECLARATIONS] --------------------------------------------------------------------

from typing import Literal
import zirbana._values

__all__ = ["project"]

def project() -> Literal["doppler.project"]:
    """A Doppler project named for the backend with one config per environment."""
    return zirbana._values.written("doppler.project")
