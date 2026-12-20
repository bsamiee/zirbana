# --- [DECLARATIONS] --------------------------------------------------------------------

from types import EllipsisType
from zirbana import _generated, _kernel

__all__ = ["order", "vps"]

def vps(*, credential: str | None | EllipsisType = ..., data_center: int | None | EllipsisType = ..., plan: str) -> _generated.CapacityHostingerVps:
    return _kernel.written({"hostinger.vps": {**({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {}), **({"dataCenter": None if data_center is None else data_center} if not (isinstance(data_center, EllipsisType)) else {}), "plan": plan}})

def order(price: str, template: int, /, *, payment_method: int | None | EllipsisType = ..., post_install_script: int | None | EllipsisType = ..., user: _generated.UserName | None = None) -> _generated.ServerHostingerOrder:
    return _kernel.written({"hostinger.order": {"price": price, "template": template, **({"paymentMethod": None if payment_method is None else payment_method} if not (isinstance(payment_method, EllipsisType)) else {}), **({"postInstallScript": None if post_install_script is None else post_install_script} if not (isinstance(post_install_script, EllipsisType)) else {}), **({"user": user} if not (user is None) else {})}})
