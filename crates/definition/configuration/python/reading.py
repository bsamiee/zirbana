from collections.abc import Callable, Mapping
from dataclasses import fields
from json import dumps
from os import environ
from re import fullmatch
from typing import Any, cast, override


class Secret(str):
    """Text a driver reads as it is, and a printed value shows as `<hidden>`."""

    __slots__ = ()

    @override
    def __repr__(self) -> str:
        return "<hidden>"


type Port = int


_FORMS: Mapping[Any, tuple[str, Callable[[str], object]]] = {
    str: ("text", str),
    Secret: ("text", Secret),
    bool: ("true or false", {"true": True, "false": False}.get),
    int: ("a whole number", lambda text: int(text) if fullmatch(r"0|-?[1-9][0-9]{0,18}", text) and -(2**63) <= int(text) < 2**63 else None),
    Port: ("a port from 1 to 65535", lambda text: int(text) if fullmatch(r"[1-9][0-9]{0,4}", text) and int(text) < 65536 else None),
}


def _read[Found](app: str, form: type[Found], values: Mapping[str, str] | None, name: str, /) -> Found:
    source = environ if values is None else values
    refused: list[str] = []

    def decode(form: Any, variable: str, /) -> Any:
        [form, *_] = getattr(form, "__metadata__", (form,))
        if form not in _FORMS:
            prefix = variable and f"{variable}_"
            return form(**{item.name: decode(item.type, prefix + item.name.removesuffix("_").upper()) for item in fields(form)})
        expected, parse = _FORMS[form]
        text = source.get(variable)
        found = None if text is None else parse(text)
        if found is None:
            refused.append(f"{variable} is not set" if text is None else f"{variable} holds {dumps(text, ensure_ascii=False)}, not {expected}")
        return found

    found = decode(form, name)
    if refused:
        advice = f": start it with `zirbana exec app:{app} -- <command>`" if source is environ else ""
        raise LookupError(f"app {app} cannot read its resources: {', '.join(refused)}{advice}")
    return cast("Found", found)
