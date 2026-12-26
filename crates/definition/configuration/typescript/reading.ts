type Values = Readonly<Record<string, string | undefined>>;

type Scalars = { text: string; secret: string; port: number; integer: number; flag: boolean };

type Entry = readonly [variable: string, form: keyof Scalars | { readonly [name: string]: string | Entry }];

type Parsed<Form> = Form extends keyof Scalars
    ? Scalars[Form]
    : { readonly [Name in keyof Form]: Form[Name] extends readonly [string, infer Held] ? Parsed<Held> : Form[Name] };

type Decode = (values: Values, faults: string[], entry: Entry) => any;
type Read = (app: string, values: Values, entry: Entry) => any;

declare const process: { readonly env: Values };

const decode: Decode = (values, faults, [variable, form]) => {
    if (typeof form !== "string") {
        const prefix = variable && `${variable}_`;
        const fields = Object.entries(form).map(([name, field]) => {
            const value = typeof field === "string" ? field : decode(values, faults, [prefix + field[0], field[1]]);
            return { name, value, shown: field[1] === "secret" ? "<hidden>" : value };
        });
        const held = Object.fromEntries(fields.map(({ name, value }) => [name, value]));
        const printed = { value: () => Object.fromEntries(fields.map(({ name, shown }) => [name, shown])) };
        const custom = Symbol.for("nodejs.util.inspect.custom");
        return Object.freeze(Object.defineProperties(held, { toJSON: printed, [custom]: printed }));
    }
    const text = values[variable];
    if (text === undefined) return void faults.push(`${variable} is not set`);
    if (form === "text" || form === "secret") return text;
    if (form === "flag" && (text === "true" || text === "false")) return text === "true";
    const number = Number(text);
    if (Number.isSafeInteger(number) && String(number) === text && (form === "integer" || (form === "port" && number > 0 && number < 65_536))) return number;
    const expected = { port: "a port from 1 to 65535", integer: "a whole number", flag: "true or false" }[form];
    return void faults.push(`${variable} holds ${JSON.stringify(text)}, not ${expected}`);
};

const read: Read = (app, values, entry) => {
    const faults = new Array();
    const found = decode(values, faults, entry);
    if (faults.length === 0) return found;
    const isEnvironment = typeof process === "object" && values === process.env;
    const advice = isEnvironment ? `: start it with \`zirbana exec app:${app} -- <command>\`` : "";
    throw new Error(`app ${app} cannot read its resources: ${faults.join(", ")}${advice}`);
};
