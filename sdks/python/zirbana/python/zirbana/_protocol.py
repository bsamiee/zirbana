"""Messages between this package and the engine's worker, written by `cargo xtask generate` from `crates/messaging/jobs/bindings.rs`."""

from typing import Literal, NotRequired, TypedDict


PROTOCOL = "efdb8d33"


type JsonValue = bool | int | float | str | list[JsonValue] | dict[str, JsonValue] | None



class WorkerOrigin(TypedDict, closed=True):
    process: str
    release: str



class WorkerConfig(TypedDict, closed=True):
    grace_period: NotRequired[str]
    """(default: \"PT8S\")"""
    lease: NotRequired[str]
    """(default: \"PT30S\")"""
    message: NotRequired[JsonValue]
    origin: NotRequired[WorkerOrigin | None]
    poll_interval: NotRequired[str]
    """(default: \"PT1S\")"""
    replica: NotRequired[str | None]
    retry: NotRequired[RetryPolicy]
    """(default: {\"attempts\":5,\"cap\":\"PT5M\",\"initial\":\"PT1S\",\"jitter\":false})"""
    schedules: NotRequired[list[Schedule]]
    timeout: NotRequired[str | None]
    version: NotRequired[str | None]



class Source(TypedDict, closed=True):
    url: str
    name: str
    group: NotRequired[Group | None]
    pool_url: NotRequired[str | None]



class Schedule(TypedDict, closed=True):
    cron: str
    missed: NotRequired[MissedTimes]
    """(default: \"newest\")"""
    name: NotRequired[str]
    """(default: \"\")"""



class RetryPolicy(TypedDict, closed=True):
    attempts: NotRequired[int]
    """(default: 5)"""
    cap: NotRequired[str]
    """(default: \"PT5M\")"""
    initial: NotRequired[str]
    """(default: \"PT1S\")"""
    jitter: NotRequired[bool]
    """(default: false)"""



class ResponseWork(TypedDict, closed=True):
    work: Envelope



class ResponseRevokeFields(TypedDict):
    delivery: str
    reason: CancellationReason



class ResponseRevoke(TypedDict, closed=True):
    revoke: ResponseRevokeFields



class ResponseRefusedFields(TypedDict):
    delivery: str
    request: int
    reason: str



class ResponseRefused(TypedDict, closed=True):
    refused: ResponseRefusedFields



class ResponseCancelFields(TypedDict):
    delivery: str
    reason: CancellationReason



class ResponseCancel(TypedDict, closed=True):
    cancel: ResponseCancelFields



class ResponseAnswerFields(TypedDict):
    delivery: str
    request: int
    value: Answer



class ResponseAnswer(TypedDict, closed=True):
    answer: ResponseAnswerFields


type Response = Literal["shutdown"] | ResponseWork | ResponseAnswer | ResponseRefused | ResponseCancel | ResponseRevoke



class Reservation(TypedDict):
    key: str
    unknown: bool
    receipt: NotRequired[str | None]



class RequestEndFields(TypedDict, closed=True):
    delivery: str
    request: int
    failure: NotRequired[Failure | None]



class RequestEnd(TypedDict, closed=True):
    end: RequestEndFields



class RequestCompleteFields(TypedDict, closed=True):
    delivery: str
    outcome: Outcome



class RequestComplete(TypedDict, closed=True):
    complete: RequestCompleteFields



class RequestCallFields(TypedDict, closed=True):
    delivery: str
    request: int
    action: Action



class RequestCall(TypedDict, closed=True):
    call: RequestCallFields


type Request = Literal["shutdown"] | RequestCall | RequestEnd | RequestComplete



class OutcomeRetryFields(TypedDict, closed=True):
    delay: NotRequired[str | None]
    reason: NotRequired[str | None]



class OutcomeRetry(TypedDict, closed=True):
    retry: OutcomeRetryFields


type OutcomeName = Literal["completed", "diverged"]



class OutcomeFailedFields(TypedDict, closed=True):
    reason: NotRequired[str | None]



class OutcomeFailed(TypedDict, closed=True):
    failed: OutcomeFailedFields


type Outcome = OutcomeRetry | OutcomeFailed | OutcomeName



class OperationWaitFields(TypedDict, closed=True):
    name: str
    timeout: str



class OperationWait(TypedDict, closed=True):
    wait: OperationWaitFields



class OperationStepFields(TypedDict, closed=True):
    name: str



class OperationStep(TypedDict, closed=True):
    step: OperationStepFields



class OperationSleepFields(TypedDict, closed=True):
    duration: str



class OperationSleep(TypedDict, closed=True):
    sleep: OperationSleepFields



class OperationEffectFields(TypedDict, closed=True):
    name: str



class OperationEffect(TypedDict, closed=True):
    effect: OperationEffectFields


type Operation = Literal["completion"] | OperationStep | OperationEffect | OperationSleep | OperationWait


type MissedTimes = Literal["newest", "all", "skip"]



class Initialize(TypedDict, closed=True):
    protocol: str
    source: Source
    slots: NotRequired[int]
    """(default: 1)"""
    worker: NotRequired[WorkerConfig]


type InitialPositionName = Literal["start", "end"]



class InitialPositionAt(TypedDict, closed=True):
    at: int


type InitialPosition = InitialPositionAt | InitialPositionName


_Group = TypedDict("_Group", {
    "from": NotRequired["InitialPosition"],
})


class Group(_Group, closed=True):
    name: str



class Failure(TypedDict, closed=True):
    code: NotRequired[str | None]
    reason: NotRequired[str | None]



class Envelope(TypedDict):
    id: str
    delivery: str
    attempt: int
    enqueued: str
    headers: dict[str, str]
    payload: JsonValue
    deadline: NotRequired[str | None]
    position: NotRequired[int | None]


type CancellationReason = Literal["shutdown", "timeout", "expired", "lost", "suspended"]



class AnswerRecorded(TypedDict, closed=True):
    recorded: JsonValue



class AnswerOpened(TypedDict, closed=True):
    opened: Reservation


type Answer = AnswerOpened | AnswerRecorded



class ActionRecordFields(TypedDict, closed=True):
    receipt: NotRequired[str | None]
    result: NotRequired[JsonValue]



class ActionRecord(TypedDict, closed=True):
    record: ActionRecordFields



class ActionOpenFields(TypedDict, closed=True):
    operation: Operation
    within: NotRequired[int | None]



class ActionOpen(TypedDict, closed=True):
    open: ActionOpenFields


type ActionName = Literal["prepare", "read"]


type Action = ActionOpen | ActionRecord | ActionName


__all__ = []
