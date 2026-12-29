import type { MessageSchema } from '#connections';
import { decodeInteger, encodeNumber } from '#exchange';

// --- [TYPES] ---------------------------------------------------------------------------

type Constant = string | number | bigint | boolean;

type Subschema = { readonly description?: string | undefined } & (
    | { readonly $ref: string }
    | { readonly enum: readonly Constant[] }
    | { readonly anyOf: readonly Subschema[] }
    | { readonly oneOf: readonly Subschema[] }
    | { readonly type: 'string' | 'number' | 'integer' | 'boolean' | 'null' }
    | { readonly type: 'array'; readonly items: Subschema }
    | {
        readonly type: 'object';
        readonly properties: Readonly<Record<string, Subschema>>;
        readonly required: readonly string[];
        readonly additionalProperties?: false | Subschema | undefined;
    }
);

type Schema = Subschema & { readonly $defs?: Readonly<Record<string, Subschema>> | undefined };

// --- [OPERATIONS] ----------------------------------------------------------------------

const typeOf = (value: unknown): string =>
    value === null ? 'null'
    : Array.isArray(value) ? 'array'
    : typeof value === 'bigint' || Number.isInteger(value) ? 'integer'
    : typeof value;

const definition = (message: Schema, reference: string): Subschema | undefined =>
    reference === '#' ? message : message.$defs?.[reference.replace('#/$defs/', '').replaceAll('~1', '/').replaceAll('~0', '~')];

const mismatch = (message: Schema, schema: Subschema | undefined, value: unknown, path: string): string | undefined => {
    if (schema === undefined) return undefined;
    if ('$ref' in schema) return mismatch(message, definition(message, schema.$ref), value, path);
    if ('enum' in schema) {
        const isKnown = schema.enum.includes(value as Constant);
        return isKnown ? undefined : `${path}: expected ${schema.enum.map((constant) => JSON.stringify(constant, encodeNumber)).join(' or ')}`;
    }
    if ('anyOf' in schema || 'oneOf' in schema) {
        const [alternatives, most] = 'oneOf' in schema ? [schema.oneOf, 1] : [schema.anyOf, Infinity];
        const fitting = alternatives.filter((alternative) => mismatch(message, alternative, value, path) === undefined).length;
        return fitting === 0 ? `${path}: matches none of its declared types` : fitting > most ? `${path}: matches more than one of its declared types` : undefined;
    }
    const found = typeOf(value);
    if (found !== schema.type && !(found === 'integer' && schema.type === 'number')) return `${path}: expected ${schema.type}, found ${found}`;
    if (schema.type === 'array') {
        return (value as readonly unknown[]).values().map((item, index) => mismatch(message, schema.items, item, `${path}/${index}`)).find((refusal) => refusal !== undefined);
    }
    if (schema.type !== 'object') return undefined;
    const { properties, required, additionalProperties } = schema;
    const fields = value as Readonly<Record<string, unknown>>;
    const absent = required.find((name) => !Object.hasOwn(fields, name));
    if (absent !== undefined) return `${path}: lacks the field ${absent}`;
    return Object.entries(fields).values().map(([name, field]) => {
        const declared = Object.hasOwn(properties, name) ? properties[name] : additionalProperties;
        return declared === false ? `${path}: has an unknown field ${name}` : mismatch(message, declared, field, `${path}/${name.replaceAll('~', '~0').replaceAll('/', '~1')}`);
    }).find((refusal) => refusal !== undefined);
};

/** Write a payload as JSON. One that the schema of its queue does not admit is refused with its path and reason. */
export const encodeMessage = (queue: { readonly name: string; readonly message?: MessageSchema<never> | undefined }, payload: unknown): string => {
    const written = JSON.stringify(payload, encodeNumber);
    const message = queue.message as Schema | undefined;
    const refusal = message && mismatch(message, message, JSON.parse(written, decodeInteger), 'payload');
    if (refusal !== undefined) throw new TypeError(`Cannot send to ${queue.name}: ${refusal}`);
    return written;
};
