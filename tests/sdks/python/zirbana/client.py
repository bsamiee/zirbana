"""Program of an app that calls the packaged engine."""

import asyncio
import json
from subprocess import TimeoutExpired
import sys
from typing import cast
from zirbana.engine import Engine, OperationError
from zirbana.operations import APPLY, CONFIG, Operation, Progress, RUN_CANCEL, RUN_FOLLOW, RunFollowInput, SuggestedCall

# --- [VALUES] ---------------------------------------------------------------------------

_, folder, operation, *arguments = sys.argv
engine = Engine(directory=folder, environment={"MODE": "production"})

# --- [OPERATIONS] -----------------------------------------------------------------------


def tell(value: object) -> None:
    """Print a value as a line of JSON."""
    sys.stdout.write(f"{json.dumps(value)}\n")


async def lose[Input, Output](call: Operation[Input, Output], request: Input) -> RunFollowInput:
    """Call an engine that ends without an answer, and return where to follow its run."""

    def note(event: Progress) -> None:
        match event:
            case {"kind": "runEvent", "phase": {"needs": {**needs}}}:
                tell([*needs])
            case _:
                pass

    try:
        await engine.invoke(call, request, on_progress=note)
    except OperationError as error:
        if error.follow is not None:
            return error.follow
    sys.exit("The run cannot be followed")


async def follow() -> object:
    """Start a run, lose the engine three times, and return how far the run is."""
    started = await lose(APPLY, {})
    cancelled = await lose(RUN_CANCEL, {**started})
    report = await engine.invoke(RUN_FOLLOW, await lose(RUN_FOLLOW, {**cancelled, "after": int(arguments[0])}))
    match report:
        case {"status": "completed", "result": {"cursor": cursor}}:
            return [cursor]
        case failed:
            return failed


async def repeat() -> object:
    """Hand an evaluated definition back to the engine."""
    match await engine.invoke(CONFIG, {}):
        case {"status": "completed", "result": definition}:
            return await engine.invoke(CONFIG, {}, definition=definition)
        case failed:
            return failed


async def comply() -> object:
    """Make the call that a failure suggests."""
    match await engine.invoke(CONFIG, {}):
        case {"status": "failed", "failure": {"next": {**suggested}}}:
            return await engine.invoke(cast("SuggestedCall", suggested), on_progress=tell)
        case answered:
            return answered


async def start() -> int:
    """Start a command on the streams of this program."""
    process = await engine.start_async(*arguments)
    return await process.wait()


def run(timeout: float | None = None) -> int:
    """Run a command, and print what it wrote."""
    try:
        ended = engine.run(*arguments, timeout=timeout)
    except TimeoutExpired as late:
        sys.exit(f"cancelled {(late.stderr or b'').decode()}")
    sys.stdout.buffer.write(ended.stdout)
    sys.stderr.buffer.write(ended.stderr)
    return ended.returncode


# --- [ENTRY_POINTS] ---------------------------------------------------------------------

match operation:
    case "follow":
        tell(asyncio.run(follow()))
    case "config":
        tell(asyncio.run(repeat()))
    case "next":
        tell(asyncio.run(comply()))
    case "start":
        sys.exit(engine.start(*arguments).wait())
    case "start_async":
        sys.exit(asyncio.run(start()))
    case "cancel":
        sys.exit(run(timeout=1))
    case _:
        sys.exit(run())
