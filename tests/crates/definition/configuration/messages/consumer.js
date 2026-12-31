import { getIncoming } from './zirbana/resources.ts';

/** @import { MovesMessage, MovesMessageMoved, ReceiptsMessage } from './zirbana/messages.ts' */
/** @import { Receiver } from 'zirbana/connections' */

/** @type {ReceiptsMessage} */
export const receipts = { id: 7, lines: [{ name: 'pen' }], state: 'open' };
/** @type {MovesMessageMoved} */
export const moves = { type: 'moved', 'read-at': 1.5, root: { label: 'a', next: { label: 'b' }, children: [] }, visits: 3 };
/** @param {MovesMessage} message */
export const label = (message) => typeof message === 'object' ? message.root?.next?.label : 'one';
/** @type {Receiver<ReceiptsMessage>} */
export const incoming = getIncoming();
// @ts-expect-error
/** @type {ReceiptsMessage} */ export const refused = { id: 7, lines: [], state: 'lost' };
// @ts-expect-error
/** @type {Receiver<string>} */ export const other = getIncoming();
