// --- [OPERATIONS] ----------------------------------------------------------------------

const decoding = {
    whole: (text, least, most) => {
        const value = Number(text);
        return Number.isInteger(value) && value >= least && value <= most && String(value) === text ? value : undefined;
    },
    scalars: {
        text: { expected: "text", parse: (text) => text },
        secret: { expected: "text", parse: (text) => text },
        port: { expected: "a port from 1 to 65535", parse: (text) => decoding.whole(text, 1, 65_535) },
        integer: { expected: "a whole number", parse: (text) => decoding.whole(text, Number.MIN_SAFE_INTEGER, Number.MAX_SAFE_INTEGER) },
        flag: { expected: "true or false", parse: (text) => text === "true" || (text === "false" ? false : undefined) },
    },
    decode: (values, variable, form, absent) => {
        if (typeof form === "object") {
            const prefix = variable && `${variable}_`;
            const fields = Object.entries(form).map(([name, field]) =>
                Array.isArray(field) ? { name, part: field[1], ...decoding.decode(values, prefix + field[0], field[1], field[2] === "absent" ? null : undefined) } : { name, part: undefined, value: field, faults: [] });
            const properties = fields.map(({ name, part, value }) => [name, part === "secret" ? { get: () => value } : { enumerable: true, value }]);
            return { value: Object.freeze(Object.defineProperties({}, Object.fromEntries(properties))), faults: fields.flatMap(({ faults }) => faults) };
        }
        const text = values[variable];
        if (text === undefined) return { value: absent, faults: absent === undefined ? [`${variable} is not set`] : [] };
        const { expected, parse } = decoding.scalars[form];
        const value = parse(text);
        return value === undefined ? { value: absent, faults: [`${variable} holds ${JSON.stringify(text)}, not ${expected}`] } : { value, faults: [] };
    },
    read: (app, [variable, form], values) => {
        const { value, faults } = decoding.decode(values ?? process.env, variable, form);
        if (faults.length === 0) return value;
        const advice = values === undefined ? `: start it with \`zirbana exec app:${app} -- <command>\`` : "";
        throw new Error(`app ${app} cannot read its resources: ${faults.join(", ")}${advice}`);
    },
}
