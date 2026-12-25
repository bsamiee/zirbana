export default {
    parsers: {
        text: ["text", (text) => text],
        secret: ["text", (text) => text],
        port: [
            "a port from 1 to 65535",
            (text) => (/^[1-9]\d{0,4}$/u.test(text) && Number(text) < 65_536 ? Number(text) : undefined),
        ],
        integer: [
            "a whole number",
            (text) => (Number.isSafeInteger(Number(text)) && String(Number(text)) === text ? Number(text) : undefined),
        ],
        flag: ["true or false", (text) => text === "true" || (text === "false" ? false : undefined)],
    },
    decode: (values, [variable, form]) => {
        if (typeof form === "string") {
            const text = values[variable];
            if (text === undefined) return { faults: [`${variable} is not set`] };
            const [expected, parse] = reader.parsers[form];
            const value = parse(text);
            if (value === undefined) return { faults: [`${variable} holds ${JSON.stringify(text)}, not ${expected}`] };
            return { value, shown: form === "secret" ? "<hidden>" : value, faults: [] };
        }
        const fields = Object.entries(form).map(([name, field]) => {
            if (typeof field === "string") return { name, value: field, shown: field, faults: [] };
            return { name, ...reader.decode(values, [variable + field[0], field[1]]) };
        });
        const held = Object.fromEntries(fields.map(({ name, value }) => [name, value]));
        const printed = { value: () => Object.fromEntries(fields.map(({ name, shown }) => [name, shown])) };
        const custom = Symbol.for("nodejs.util.inspect.custom");
        const value = Object.freeze(Object.defineProperties(held, { toJSON: printed, [custom]: printed }));
        return { value, shown: value, faults: fields.flatMap(({ faults }) => faults) };
    },
    read: (values, entry) => {
        const { value, faults } = reader.decode(values, entry);
        if (faults.length === 0) return value;
        const isEnvironment = typeof process === "object" && values === process.env;
        const advice = isEnvironment ? `: start it with \`zirbana exec app:${app} -- <command>\`` : "";
        throw new Error(`app ${app} cannot read its resources: ${faults.join(", ")}${advice}`);
    },
};
