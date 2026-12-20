# --- [DECLARATIONS] --------------------------------------------------------------------

from types import EllipsisType
from zirbana import _generated, _kernel

__all__ = ["network"]

def network(endpoint: str, /, *, credential: str | None | EllipsisType = ...) -> _generated.NetworkNetbirdNetwork:
    return _kernel.written({"netbird.network": {"endpoint": endpoint, **({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {})}})
