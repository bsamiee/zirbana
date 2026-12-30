"""Messages between this package and the engine's worker, written by `cargo xtask generate` from `crates/messaging/jobs/bindings.rs`."""

from typing import Literal, NotRequired, TypedDict

PROTOCOL = "ded0a36d"

type JsonValue = bool | int | float | str | list[JsonValue] | dict[str, JsonValue] | None


type Action = ActionName | ActionOpen | ActionRecord


type ActionName = Literal["prepare", "read"]


class ActionOpen(TypedDict, closed=True):
    open: ActionOpenFields


class ActionOpenFields(TypedDict, closed=True):
    operation: Operation
    within: NotRequired[int | None]


class ActionRecord(TypedDict, closed=True):
    record: ActionRecordFields


class ActionRecordFields(TypedDict, closed=True):
    receipt: NotRequired[str | None]
    result: NotRequired[JsonValue]


type Answer = AnswerOpened | AnswerRecorded


class AnswerOpened(TypedDict, closed=True):
    opened: Reservation


class AnswerRecorded(TypedDict, closed=True):
    recorded: JsonValue


type CancellationReason = Literal["timeout", "expired", "shutdown", "lost", "suspended"]


class Envelope(TypedDict, closed=True):
    id: str
    delivery: str
    attempt: int
    enqueued: str
    headers: dict[str, str]
    payload: JsonValue
    deadline: NotRequired[str | None]
    position: NotRequired[int | None]


class Failure(TypedDict, closed=True):
    code: NotRequired[str | None]
    reason: NotRequired[str | None]


_Group = TypedDict("_Group", {
    "from": "NotRequired[InitialPosition]",
})


class Group(_Group, closed=True):
    name: str


type InitialPosition = InitialPositionName | InitialPositionAt


class InitialPositionAt(TypedDict, closed=True):
    at: int


type InitialPositionName = Literal["start", "end"]


class Initialize(TypedDict, closed=True):
    protocol: str
    source: Source
    slots: NotRequired[int]
    worker: NotRequired[WorkerConfig]


type MissedTimes = Literal["newest", "all", "skip"]


type Operation = OperationCompletion | OperationStep | OperationEffect | OperationSleep | OperationWait


type OperationCompletion = Literal["completion"]


class OperationEffect(TypedDict, closed=True):
    effect: OperationEffectFields


class OperationEffectFields(TypedDict, closed=True):
    name: str


class OperationSleep(TypedDict, closed=True):
    sleep: OperationSleepFields


class OperationSleepFields(TypedDict, closed=True):
    duration: str


class OperationStep(TypedDict, closed=True):
    step: OperationStepFields


class OperationStepFields(TypedDict, closed=True):
    name: str


class OperationWait(TypedDict, closed=True):
    wait: OperationWaitFields


class OperationWaitFields(TypedDict, closed=True):
    name: str
    timeout: str


type Outcome = OutcomeName | OutcomeRetry | OutcomeFailed


class OutcomeFailed(TypedDict, closed=True):
    failed: OutcomeFailedFields


class OutcomeFailedFields(TypedDict, closed=True):
    reason: NotRequired[str | None]


type OutcomeName = Literal["completed", "diverged"]


class OutcomeRetry(TypedDict, closed=True):
    retry: OutcomeRetryFields


class OutcomeRetryFields(TypedDict, closed=True):
    delay: NotRequired[str | None]
    reason: NotRequired[str | None]


type Request = RequestShutdown | RequestCall | RequestEnd | RequestComplete


class RequestCall(TypedDict, closed=True):
    call: RequestCallFields


class RequestCallFields(TypedDict, closed=True):
    delivery: str
    request: int
    action: Action


class RequestComplete(TypedDict, closed=True):
    complete: RequestCompleteFields


class RequestCompleteFields(TypedDict, closed=True):
    delivery: str
    outcome: Outcome


class RequestEnd(TypedDict, closed=True):
    end: RequestEndFields


class RequestEndFields(TypedDict, closed=True):
    delivery: str
    request: int
    failure: NotRequired[Failure | None]


type RequestShutdown = Literal["shutdown"]


class Reservation(TypedDict, closed=True):
    key: str
    unknown: bool
    receipt: NotRequired[str | None]


type Response = ResponseShutdown | ResponseWork | ResponseAnswer | ResponseRefused | ResponseCancel | ResponseRevoke


class ResponseAnswer(TypedDict, closed=True):
    answer: ResponseAnswerFields


class ResponseAnswerFields(TypedDict, closed=True):
    delivery: str
    request: int
    value: Answer


class ResponseCancel(TypedDict, closed=True):
    cancel: ResponseCancelFields


class ResponseCancelFields(TypedDict, closed=True):
    delivery: str
    reason: CancellationReason


class ResponseRefused(TypedDict, closed=True):
    refused: ResponseRefusedFields


class ResponseRefusedFields(TypedDict, closed=True):
    delivery: str
    request: int
    reason: str


class ResponseRevoke(TypedDict, closed=True):
    revoke: ResponseRevokeFields


class ResponseRevokeFields(TypedDict, closed=True):
    delivery: str
    reason: CancellationReason


type ResponseShutdown = Literal["shutdown"]


class ResponseWork(TypedDict, closed=True):
    work: Envelope


class RetryPolicy(TypedDict, closed=True):
    attempts: NotRequired[int]
    cap: NotRequired[str]
    initial: NotRequired[str]
    jitter: NotRequired[bool]


class Schedule(TypedDict, closed=True):
    cron: str
    missed: NotRequired[MissedTimes]
    name: NotRequired[str]


class Source(TypedDict, closed=True):
    url: str
    name: str
    group: NotRequired[Group | None]
    pool_url: NotRequired[str | None]


class WorkerConfig(TypedDict, closed=True):
    grace_period: NotRequired[str]
    lease: NotRequired[str]
    message: NotRequired[JsonValue]
    origin: NotRequired[WorkerOrigin | None]
    poll_interval: NotRequired[str]
    replica: NotRequired[str | None]
    retry: NotRequired[RetryPolicy]
    schedules: NotRequired[list[Schedule]]
    timeout: NotRequired[str | None]
    version: NotRequired[str | None]


class WorkerOrigin(TypedDict, closed=True):
    process: str
    release: str


__all__ = ()
