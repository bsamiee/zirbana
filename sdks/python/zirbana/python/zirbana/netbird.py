# --- [DECLARATIONS] ---------------------------------------------------------------------

from typing import cast
import zirbana
import zirbana._values

__all__ = ["network"]

def network(endpoint: str, /, *, credential: str | None = None) -> zirbana.MeshNetbirdNetwork:
    return cast(zirbana.MeshNetbirdNetwork, zirbana._values.build({"builder":"netbird.network","kind":"Mesh","tag":"netbird.network","arguments":["endpoint"]}, {"endpoint": endpoint, "credential": credential}))
