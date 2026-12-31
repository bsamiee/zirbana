"""Stand-ins for the engine, and the C# program that plays the same exchanges as Python."""

from collections.abc import Callable
from contextlib import AbstractAsyncContextManager, AbstractContextManager
import json
import os
from pathlib import Path
from string.templatelib import Template
import subprocess
from typing import Any, Final, override
from unittest.mock import MagicMock
from psycopg import adapters, AsyncConnection, Connection
from psycopg.pq import TransactionStatus
import pytest
from zirbana.engine import Engine

# --- [VALUES] ---------------------------------------------------------------------------

ROOT: Final = Path(__file__).resolve().parents[4]

PROJECT: Final = f"""\
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup><TargetFramework>net11.0</TargetFramework><OutputType>Exe</OutputType><ImplicitUsings>enable</ImplicitUsings><Nullable>enable</Nullable></PropertyGroup>
  <ItemGroup>
    <Compile Include="{ROOT}/tests/sdks/dotnet/Zirbana.Engine/*.cs" />
    <PackageReference Include="Npgsql" Version="11.0.0" />
    <ProjectReference Include="{ROOT}/sdks/dotnet/Zirbana.Engine/Zirbana.Engine.csproj" />
  </ItemGroup>
  <Import Project="{ROOT}/sdks/dotnet/Zirbana/Zirbana.targets" />
</Project>
"""

# --- [TYPES] ----------------------------------------------------------------------------


class Statement:
    """Statement over a stand-in for a connection, which answers it itself."""

    def __init__(self, connection: Any, **_: object) -> None:
        """Keep the connection that answers."""
        self.connection = connection
        self.answer: object = None

    def execute(self, statement: Template, **_: object) -> Any:
        """Take the only value of the answer."""
        self.answer = self.connection.answers(statement)
        return self

    def __next__(self) -> object:
        """Return the value."""
        return self.answer


class AsyncStatement(Statement):
    """Statement that is awaited."""

    @override
    async def execute(self, statement: Template, **_: object) -> Any:
        """Take the only value of the answer."""
        return super().execute(statement)

    async def __anext__(self) -> object:
        """Return the value."""
        return self.answer


# --- [FIXTURES] -------------------------------------------------------------------------


@pytest.fixture
def connection(monkeypatch: pytest.MonkeyPatch) -> Callable[..., Any]:
    """Stand in for a connection of an app, with a function that answers its statements and the transaction it opens."""
    monkeypatch.setattr("zirbana._psycopg.Cursor", Statement)
    monkeypatch.setattr("zirbana._psycopg.AsyncCursor", AsyncStatement)

    def connect(kind: type[Connection[Any] | AsyncConnection[Any]], transaction: AbstractContextManager[object] | AbstractAsyncContextManager[object], answers: Callable[[Template], object]) -> Any:
        stand_in = MagicMock(spec=kind, adapters=adapters, answers=answers, info=MagicMock(transaction_status=TransactionStatus.IDLE))
        stand_in.transaction.return_value = transaction
        return stand_in

    return connect


@pytest.fixture
def script(tmp_path: Path) -> Callable[..., Engine]:
    """Put a program in the engine's place that plays the turns of an exchange and notes what it is sent."""

    def play(**exchange: object) -> Engine:
        (tmp_path / "internal").write_bytes((ROOT / "tests/sdks/engine.js").read_bytes())
        (tmp_path / "work.json").write_text(json.dumps(exchange), encoding="utf-8")
        return Engine(directory=tmp_path, executable="node")

    return play


@pytest.fixture
def answers() -> Callable[[Path], list[list[Any]]]:
    """Read what the engine of a folder was sent, the opening line first."""
    return lambda folder: [json.loads(line) for line in (folder / "answers").read_text(encoding="utf-8").removesuffix("\n").split("\n")]


@pytest.fixture(scope="session")
def client(tmp_path_factory: pytest.TempPathFactory) -> Path:
    """Build the C# program once for all suites."""
    folder = tmp_path_factory.mktemp("dotnet")
    (folder / "Client.csproj").write_text(PROJECT, encoding="utf-8")
    build = ("dotnet", "build", "--nologo", "--disable-build-servers", "-warnaserror", "--artifacts-path", folder / "built", folder)
    subprocess.run(build, check=True, env={**os.environ, "DOTNET_CLI_HOME": str(folder)})
    return folder / "built/bin/Client/debug/Client.dll"


@pytest.fixture(scope="session")
def dotnet(client: Path) -> Callable[..., Any]:
    """Run an operation of the C# program and return the JSON it prints."""

    def run(operation: str, *arguments: str | Path) -> Any:
        printed = subprocess.run(("dotnet", client, operation, *arguments), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, check=True, timeout=60).stdout
        return json.loads(printed)

    return run
