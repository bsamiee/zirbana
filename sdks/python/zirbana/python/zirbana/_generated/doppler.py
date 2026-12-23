# --- [DECLARATIONS] --------------------------------------------------------------------

from typing import Literal
from zirbana import _kernel

__all__ = ["project"]

def project() -> Literal["doppler.project"]:
    """A Doppler project named for the backend with one config per environment."""
    return _kernel.written("doppler.project")
