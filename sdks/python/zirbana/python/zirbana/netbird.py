# --- [DECLARATIONS] --------------------------------------------------------------------

from types import EllipsisType
from zirbana import definition
import zirbana.values

__all__ = ["network"]

def network(endpoint: str, /, *, credential: str | None | EllipsisType = ...) -> definition.NetworkNetbirdNetwork:
    return zirbana.values.written({"netbird.network": {"endpoint": endpoint, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {})}})
