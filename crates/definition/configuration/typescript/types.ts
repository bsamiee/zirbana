type Values = Readonly<Record<string, string | undefined>>;

type Scalars = {
    readonly text: string;
    readonly secret: string;
    readonly port: number;
    readonly integer: number;
    readonly flag: boolean;
};

type Fields = { readonly [name: string]: string | Entry };

type Form = keyof Scalars | Fields;

type Entry<Of extends Form = Form> = readonly [variable: string, form: Of];

type Parsed<Of> = Of extends keyof Scalars
    ? Scalars[Of]
    : { readonly [Name in keyof Of]: Of[Name] extends Entry<infer Held> ? Parsed<Held> : Of[Name] };

type Parser<Held> = readonly [expected: string, parse: (text: string) => Held | undefined];

type Reader = {
    readonly parsers: { readonly [Name in keyof Scalars]: Parser<Scalars[Name]> };
    readonly faults: (values: Values, entry: Entry) => readonly string[];
    readonly value: (values: Values, entry: Entry) => any;
    readonly read: <Of extends Form>(values: Values, entry: Entry<Of>) => Parsed<Of>;
};
