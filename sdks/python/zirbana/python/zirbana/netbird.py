# --- [DECLARATIONS] ---------------------------------------------------------------------

from typing import cast
import zirbana
import zirbana._values

__all__ = ["network"]

def network(endpoint: str, /, *, credential: str | None = None) -> zirbana.MeshNetbirdNetwork:
    return cast(zirbana.MeshNetbirdNetwork, zirbana._values.written("Mesh", {"endpoint": endpoint, "credential": credential}, tag="netbird.network"))
