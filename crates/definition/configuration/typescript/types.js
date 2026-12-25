/** @typedef {{ text: string, secret: string, port: number, integer: number, flag: boolean }} Scalars */

/**
 * @template Of
 * @typedef {Of extends keyof Scalars
 *     ? Scalars[Of]
 *     : { readonly [Name in keyof Of]: Of[Name] extends readonly [string, infer Held] ? Parsed<Held> : Of[Name] }
 * } Parsed
 */
