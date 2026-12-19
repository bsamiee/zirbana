# --- [DECLARATIONS] --------------------------------------------------------------------

from zirbana import _generated, _kernel

__all__ = ["vps"]

def vps(*, data_center: int | None = None, plan: str) -> _generated.CapacityHostingerVps:
    return _kernel.written({"hostinger.vps": {**({"dataCenter": data_center} if data_center is not None else {}), "plan": plan}})
