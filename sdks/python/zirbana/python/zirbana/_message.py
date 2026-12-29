"""Compare a payload with the JSON Schema that a definition declares for the messages of a queue or stream."""

from collections.abc import Mapping
from itertools import chain
import json
from typing import Any

# --- [OPERATIONS] -----------------------------------------------------------------------


def _type(value: object, /) -> str:
    match value:
        case None:
            return "null"
        case bool():
            return "boolean"
        case int():
            return "integer"
        case float():
            return "integer" if value.is_integer() else "number"
        case str():
            return "string"
        case list():
            return "array"
        case _:
            return "object"


def mismatch(message: Mapping[str, Any], schema: Mapping[str, Any] | None, value: Any, path: str = "payload", /) -> str | None:
    """Return the path and reason of the first part of a decoded payload that its schema does not admit."""
    found = _type(value)
    match schema:
        case {"$ref": "#"}:
            return mismatch(message, message, value, path)
        case {"$ref": str(reference)}:
            name = reference.removeprefix("#/$defs/").replace("~1", "/").replace("~0", "~")
            return mismatch(message, message["$defs"][name], value, path)
        case {"enum": constants}:
            is_known = any(value == constant and found == _type(constant) for constant in constants)
            return None if is_known else f"{path}: expected {' or '.join(json.dumps(constant, ensure_ascii=False) for constant in constants)}"
        case {"anyOf": alternatives} | {"oneOf": alternatives}:
            fitting = sum(mismatch(message, alternative, value, path) is None for alternative in alternatives)
            if fitting == 0:
                return f"{path}: matches none of its declared types"
            return f"{path}: matches more than one of its declared types" if fitting > 1 and "oneOf" in schema else None
        case {"type": str(expected)} if found != expected and (found, expected) != ("integer", "number"):
            return f"{path}: expected {expected}, found {found}"
        case {"items": items}:
            return next(filter(None, (mismatch(message, items, item, f"{path}/{index}") for index, item in enumerate(value))), None)
        case {"properties": properties, "required": required}:
            others = schema.get("additionalProperties")
            absent = (f"{path}: lacks the field {name}" for name in required if name not in value)
            refused = (
                f"{path}: has an unknown field {name}" if declared is False else mismatch(message, declared, field, f"{path}/{name.replace('~', '~0').replace('/', '~1')}")
                for name, field in value.items()
                for declared in (properties.get(name, others),)
            )
            return next(filter(None, chain(absent, refused)), None)
        case _:
            return None
