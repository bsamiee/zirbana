import { Validator } from 'ata-validator';
import type { MessageSchema, Sender } from '#connections';
import { encode } from '#exchange';

// --- [VALUES] --------------------------------------------------------------------------

/** Lists and records within each other that a worker reads. */
const DEEPEST = 127;

const validators = new WeakMap<MessageSchema<never>, Validator>();

// --- [OPERATIONS] ----------------------------------------------------------------------

const compileSchema = (schema: MessageSchema<never>): Validator =>
    new Validator(JSON.parse(encode(schema)) as object, { assertFormat: false, useDefaults: false });

const isWithin = (value: unknown, levels: number): boolean =>
    typeof value !== 'object' || value === null || (levels > 0 && Object.values(value).every((part) => isWithin(part, levels - 1)));

const findMismatch = (schema: MessageSchema<never>, payload: unknown): string | undefined => {
    if (!isWithin(payload, DEEPEST)) return `payload: nests deeper than ${DEEPEST} levels`;
    const [mismatch] = validators.getOrInsertComputed(schema, compileSchema).validate(payload).errors;
    return mismatch && `payload${mismatch.instancePath}: ${mismatch.message} (${mismatch.schemaPath})`;
};

/** Text of a payload. Throws a `TypeError` with the path and the broken rule when the declared schema does not admit it. */
const encodeMessage = ({ name, message: schema }: Pick<Sender<never>, 'name' | 'message'>, payload: unknown): string => {
    const written = encode(payload);
    const mismatch = schema && findMismatch(schema, JSON.parse(written));
    if (mismatch === undefined) return written;
    throw new TypeError(`Cannot send to ${name}: ${mismatch}`);
};

// --- [EXPORTS] -------------------------------------------------------------------------

export { encodeMessage };
