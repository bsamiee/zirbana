# --- [DECLARATIONS] ---------------------------------------------------------------------

from types import EllipsisType
import zirbana
import zirbana._values

__all__ = ["network"]

def network(endpoint: str, /, *, credential: str | None | EllipsisType = ...) -> zirbana.NetworkNetbirdNetwork:
    return zirbana._values.written({"netbird.network": {"endpoint": endpoint, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {})}})
