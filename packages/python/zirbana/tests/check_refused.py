"""Calls the type checkers refuse, each line naming the rule it breaks."""

from zirbana import app, backend, Container, container, daemon, DaemonId

# --- [REFUSED] --------------------------------------------------------------------------

container("a", "img")  # ty: ignore[missing-argument, too-many-positional-arguments]
backend(backend="tools")  # ty: ignore[positional-only-parameter-as-kwarg]
daemon(command=("x",))  # ty: ignore[missing-argument]
container("a")  # ty: ignore[missing-argument]
container("a", image="img", bogus=1)  # ty: ignore[unknown-argument]
daemon("b", command=("x",), after=[container("a", image="img")])  # ty: ignore[invalid-argument-type]
daemon("b", command=("x",), after=["daemon:a"])  # ty: ignore[invalid-argument-type]
container("a", image="img", keep={"restart": "sometimes"})  # ty: ignore[invalid-argument-type]
container("a", image="img", keep={"backoff": "10s"})  # ty: ignore[invalid-argument-type, unknown-typed-dict-constructor-key]
app("docs", {"files": {}})  # ty: ignore[invalid-argument-type]
app("docs", {"files": {"folder": "dist", "from": "bad"}})  # ty: ignore[invalid-argument-type]
identity_as_text: Container = {"id": "container:a", "image": "img"}  # ty: ignore[invalid-argument-type]
identity_of_another_kind: Container = {"id": DaemonId("daemon:a"), "image": "img"}  # ty: ignore[invalid-argument-type]
