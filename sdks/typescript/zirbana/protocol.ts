// Messages between this package and the engine's worker, written by `cargo xtask generate` from `crates/messaging/jobs/bindings.rs`.

// --- [PROTOCOL] ------------------------------------------------------------------------

export const protocol = "ded0a36d";

export type JsonValue = null | boolean | number | bigint | string | readonly JsonValue[] | { readonly [key: string]: JsonValue };

export type Action = ActionOpen | ActionRecord | ActionName;

export type ActionName = "prepare" | "read";

export interface ActionOpen {
    readonly open: ActionOpenFields;
}

export interface ActionOpenFields {
    readonly operation: Operation;
    readonly within?: number | null;
}

export interface ActionRecord {
    readonly record: ActionRecordFields;
}

export interface ActionRecordFields {
    readonly receipt?: string | null;
    readonly result?: JsonValue;
}

export type Answer = AnswerOpened | AnswerRecorded;

export interface AnswerOpened {
    readonly opened: Reservation;
}

export interface AnswerRecorded {
    readonly recorded: JsonValue;
}

export type CancellationReason = "timeout" | "expired" | "shutdown" | "lost" | "suspended";

export interface Envelope {
    readonly id: string;
    readonly delivery: string;
    readonly attempt: number;
    readonly enqueued: string;
    readonly headers: { readonly [key: string]: string };
    readonly payload: JsonValue;
    readonly deadline?: string | null;
    readonly position?: number | bigint | null;
}

export interface Failure {
    readonly code?: string | null;
    readonly reason?: string | null;
}

export interface Group {
    readonly name: string;
    /** (default: "start") */
    readonly from?: InitialPosition;
}

export type InitialPosition = InitialPositionAt | InitialPositionName;

export interface InitialPositionAt {
    readonly at: number | bigint;
}

export type InitialPositionName = "start" | "end";

export interface Initialize {
    readonly protocol: string;
    readonly source: Source;
    /** (default: 1) */
    readonly slots?: number;
    readonly worker?: WorkerConfig;
}

export type MissedTimes = "newest" | "all" | "skip";

export type Operation = OperationStep | OperationEffect | OperationSleep | OperationWait | "completion";

export interface OperationEffect {
    readonly effect: OperationEffectFields;
}

export interface OperationEffectFields {
    readonly name: string;
}

export interface OperationSleep {
    readonly sleep: OperationSleepFields;
}

export interface OperationSleepFields {
    readonly duration: string;
}

export interface OperationStep {
    readonly step: OperationStepFields;
}

export interface OperationStepFields {
    readonly name: string;
}

export interface OperationWait {
    readonly wait: OperationWaitFields;
}

export interface OperationWaitFields {
    readonly name: string;
    readonly timeout: string;
}

export type Outcome = OutcomeRetry | OutcomeFailed | OutcomeName;

export interface OutcomeFailed {
    readonly failed: OutcomeFailedFields;
}

export interface OutcomeFailedFields {
    readonly reason?: string | null;
}

export type OutcomeName = "completed" | "diverged";

export interface OutcomeRetry {
    readonly retry: OutcomeRetryFields;
}

export interface OutcomeRetryFields {
    readonly delay?: string | null;
    readonly reason?: string | null;
}

export type Request = RequestCall | RequestEnd | RequestComplete | "shutdown";

export interface RequestCall {
    readonly call: RequestCallFields;
}

export interface RequestCallFields {
    readonly delivery: string;
    readonly request: number;
    readonly action: Action;
}

export interface RequestComplete {
    readonly complete: RequestCompleteFields;
}

export interface RequestCompleteFields {
    readonly delivery: string;
    readonly outcome: Outcome;
}

export interface RequestEnd {
    readonly end: RequestEndFields;
}

export interface RequestEndFields {
    readonly delivery: string;
    readonly request: number;
    readonly failure?: Failure | null;
}

export interface Reservation {
    readonly key: string;
    readonly unknown: boolean;
    readonly receipt?: string | null;
}

export type Response = ResponseWork | ResponseAnswer | ResponseRefused | ResponseCancel | ResponseRevoke | "shutdown";

export interface ResponseAnswer {
    readonly answer: ResponseAnswerFields;
}

export interface ResponseAnswerFields {
    readonly delivery: string;
    readonly request: number;
    readonly value: Answer;
}

export interface ResponseCancel {
    readonly cancel: ResponseCancelFields;
}

export interface ResponseCancelFields {
    readonly delivery: string;
    readonly reason: CancellationReason;
}

export interface ResponseRefused {
    readonly refused: ResponseRefusedFields;
}

export interface ResponseRefusedFields {
    readonly delivery: string;
    readonly request: number;
    readonly reason: string;
}

export interface ResponseRevoke {
    readonly revoke: ResponseRevokeFields;
}

export interface ResponseRevokeFields {
    readonly delivery: string;
    readonly reason: CancellationReason;
}

export interface ResponseWork {
    readonly work: Envelope;
}

export interface RetryPolicy {
    /** (default: 5) */
    readonly attempts?: number;
    /** (default: "PT5M") */
    readonly cap?: string;
    /** (default: "PT1S") */
    readonly initial?: string;
    /** (default: false) */
    readonly jitter?: boolean;
}

export interface Schedule {
    readonly cron: string;
    /** (default: "newest") */
    readonly missed?: MissedTimes;
    /** (default: "") */
    readonly name?: string;
}

export interface Source {
    readonly url: string;
    readonly name: string;
    readonly group?: Group | null;
    readonly pool_url?: string | null;
}

export interface WorkerConfig {
    /** (default: "PT8S") */
    readonly grace_period?: string;
    /** (default: "PT30S") */
    readonly lease?: string;
    readonly message?: JsonValue;
    readonly origin?: WorkerOrigin | null;
    /** (default: "PT1S") */
    readonly poll_interval?: string;
    readonly replica?: string | null;
    /** (default: {"attempts":5,"cap":"PT5M","initial":"PT1S","jitter":false}) */
    readonly retry?: RetryPolicy;
    readonly schedules?: ReadonlyArray<Schedule>;
    readonly timeout?: string | null;
    readonly version?: string | null;
}

export interface WorkerOrigin {
    readonly process: string;
    readonly release: string;
}
