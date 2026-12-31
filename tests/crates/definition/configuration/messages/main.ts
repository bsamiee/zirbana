import { send, work, type Transaction } from 'zirbana/jobs';
import type {
    AnyMessage, DotnetMessage, FoldersMessage, InboxMessage, MovesMessage, MovesMessageMoved, PaymentsMessage, PaymentsMessageMoved, PingMessage, PydanticMessage, ReceiptMessage, ReceiptsMessage,
    ReceiptsMessageState, SchemarsMessage, SentMessage, ShapesMessage, ZodMessage,
} from './zirbana/messages.ts';
import { getIncoming, getMoves, getReceipts } from './zirbana/resources.ts';

declare const transaction: Transaction;

// --- [CONNECTIONS]

const receipts: ReceiptsMessage = { id: 7, lines: [{ name: 'pen' }], state: 'open' };
await send(transaction, getReceipts(), receipts);
await send(transaction, getReceipts(), { ...receipts, id: 9007199254740993n, amounts: [2.5], ledger: 9007199254740993n });
await work(getIncoming(), (job) => {
    const identifier = BigInt(job.payload.id);
    const first: string | undefined = job.payload.lines[0]?.name;
    if (first === undefined || identifier < 0n) return { failed: {} };
});
const moves: MovesMessageMoved = { type: 'moved', 'read-at': 1.5, root: { label: 'a', next: { label: 'b' }, children: [] }, visits: 3 };
await send(transaction, getMoves(), moves);
// @ts-expect-error
await send(transaction, getMoves(), { type: 'moved', root: { label: 'a', next: { label: 1 } } });
// @ts-expect-error
await send(transaction, getReceipts(), { id: '7', lines: [], state: 'open' });
// @ts-expect-error
await work(getIncoming(), (job) => void job.payload.total);

// --- [CASES]

const state: ReceiptsMessageState = 'paid';
export const label = (message: MovesMessage): string | undefined => typeof message === 'object' ? message.root?.next?.children?.[0]?.label ?? message.type : state;
export const amount = (message: PaymentsMessage): number | bigint => message.type === 'paid' ? message.amount : 0;
export const account = (message: SchemarsMessage | PydanticMessage | ZodMessage | NonNullable<DotnetMessage>): string => message.kind === 'card' ? message.last4 : message.iban;
export const id = (message: ZodMessage & { kind: 'card' }): number => message.id;
export const to = (message: ShapesMessage): string => typeof message.effect === 'object' ? message.effect.Mail.to : message.effect;
export const high = (message: ShapesMessage): number | undefined => message.levels.high;

// --- [VALUES]

export const moved: PaymentsMessageMoved = { type: 'moved', address: 'here', visits: 3 };
export const folders: FoldersMessage = [[], [[]]];
export const receipt: readonly ReceiptMessage[] = [{ id: 7 }, null];
export const empty: readonly [PingMessage, AnyMessage, DotnetMessage] = [{}, { field: [7] }, null];
export const inbox: InboxMessage = { state: 'held', at: [1, 'a'], note: { any: true } };
export const shapes: ShapesMessage = {
    first: { kind: 'card', last4: '4242' }, paid: { kind: 'bank', last4: '11' }, effect: { Mail: { to: 'a' } }, levels: { high: 7 }, status: { code: 2 }, amount: '0.10',
};
export const sent: SentMessage = { kind: 'card', last4: '4242', size: 7 };

// --- [REFUSALS]

// @ts-expect-error
export const refunded: PaymentsMessage = { type: 'refunded', amount: 7 };
// @ts-expect-error
export const closed: PingMessage = { field: 7 };
// @ts-expect-error
export const text: PingMessage = 'text';
// @ts-expect-error
export const open: AnyMessage = 'text';
// @ts-expect-error
export const cash: ZodMessage = { kind: 'cash' };
// @ts-expect-error
export const untagged: PydanticMessage = { last4: '4242' };
// @ts-expect-error
export const short: InboxMessage = { state: 'open', at: [1] };
// @ts-expect-error
export const third: ShapesMessage['status'] = { code: 3 };
// @ts-expect-error
export const both: ShapesMessage['effect'] = { Mail: { to: 'a' }, Fax: 1 };
