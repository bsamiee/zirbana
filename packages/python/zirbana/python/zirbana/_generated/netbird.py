# --- [DECLARATIONS] --------------------------------------------------------------------

from zirbana import _generated, _kernel

__all__ = ["network"]

def network(endpoint: str, /) -> _generated.NetworkNetbirdNetwork:
    return _kernel.written({"netbird.network": {"endpoint": endpoint}})
