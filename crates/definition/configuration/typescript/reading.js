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
    faults: (values, [variable, form]) => {
        if (typeof form === "object") {
            const entries = Object.values(form).filter((field) => typeof field !== "string");
            return entries.flatMap(([suffix, held]) => reader.faults(values, [variable + suffix, held]));
        }
        const text = values[variable];
        const [expected, parse] = reader.parsers[form];
        if (text === undefined) return [`${variable} is not set`];
        return parse(text) === undefined ? [`${variable} holds ${JSON.stringify(text)}, not ${expected}`] : [];
    },
    value: (values, [variable, form]) => {
        if (typeof form === "string") return reader.parsers[form][1](values[variable] ?? "");
        const fields = Object.entries(form).map(([name, field]) => {
            if (typeof field === "string") return { name, value: field, shown: field };
            const value = reader.value(values, [variable + field[0], field[1]]);
            return { name, value, shown: field[1] === "secret" ? "<hidden>" : value };
        });
        const held = Object.fromEntries(fields.map(({ name, value }) => [name, value]));
        const printed = { value: () => Object.fromEntries(fields.map(({ name, shown }) => [name, shown])) };
        const custom = Symbol.for("nodejs.util.inspect.custom");
        return Object.freeze(Object.defineProperties(held, { toJSON: printed, [custom]: printed }));
    },
    read: (values, entry) => {
        const faults = reader.faults(values, entry).join(", ");
        if (faults === "") return reader.value(values, entry);
        const command = `zirbana exec app:${app} -- <command>`;
        throw new Error(`app ${app} cannot read its resources: ${faults}: start it with \`${command}\``);
    },
};
