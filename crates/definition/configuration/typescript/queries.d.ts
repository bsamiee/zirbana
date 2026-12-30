// --- [TYPES] ---------------------------------------------------------------------------

/** Array of any number of dimensions. */
export type List<Item> = readonly (Item | List<Item>)[];

type Typed = readonly [type: number, value: unknown];

interface Driver {
    readonly defaults: {
        readonly parsers: Readonly<Record<number, ((text: unknown) => unknown) | undefined>>;
        readonly serializers: Readonly<Record<number, ((value: unknown) => unknown) | undefined>>;
    };
    readonly moments: ReadonlySet<number>;
    readonly reader: (type: number) => ((text: string) => unknown) | undefined;
    readonly write: (parameter: Typed) => unknown;
    readonly run: (sql: postgres.ISql<{}>, text: string, parameters: readonly Typed[], columns: readonly number[]) => postgres.PendingQuery<any>;
}
