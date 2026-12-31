/** What a caller states beside the input of a call. */
export interface CallOptions {
    /** Ends the call and the stream it answers with. Both fail with the reason of the signal. */
    readonly signal?: AbortSignal | undefined;
    /** Headers beside those of the description, such as `authorization`. They replace the client's own of the same name. */
    readonly headers?: ConstructorParameters<typeof Headers>[0] | undefined;
}

type Digit = 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9;

/** Every status of a class but the `Stated` ones, such as 500 to 599 for `StatusCode<5>`. */
export type StatusCode<Class extends 1 | 2 | 3 | 4 | 5 = 1 | 2 | 3 | 4 | 5, Stated extends number = never> =
    `${Class}${Digit}${Digit}` extends infer Text ? Text extends `${infer Status extends number}` ? Exclude<Status, Stated> : never : never;

/** Answer to an operation whose description has more than one successful status. */
export interface Answer<Status extends number = number, Body = unknown> {
    readonly status: Status;
    readonly body: Body;
}

/** Server-sent event of a name that the description lists. Where it lists none, events of every name have this form. */
export interface ServerSentEvent<Name extends string = string, Data = unknown> {
    /** Name that the server gave the event, else `message`. */
    readonly event: Name;
    /** Last ID that the server sent, or empty text. */
    readonly id: string;
    readonly data: Data;
}

/** Server-sent event of a name that the description does not list, such as one of a newer server. */
export interface UnrecognizedEvent<Data = string> {
    readonly event?: never;
    /** Name that the server gave the event, else `message`. */
    readonly name: string;
    /** Last ID that the server sent, or empty text. */
    readonly id: string;
    readonly data: Data;
}

/** Error of a call whose answer is no result. `body` has the documented type. For any other answer it is the JSON, else the text, that arrived. */
export interface Failure<Operation extends string = string, Status extends number = number, Body = unknown> extends Error {
    readonly operation: Operation;
    readonly status: Status;
    readonly headers: Headers;
    readonly body: Body;
}
