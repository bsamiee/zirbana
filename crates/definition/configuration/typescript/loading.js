const server = {
    load: async (url, init) => {
        const response = await fetch(url, init);
        if (!response.ok) throw new Error(`Could not load ${url}: ${response.status}`);
        const values = await response.json();
        if (!(values instanceof Object && Object.values(values).every((value) => typeof value === "string"))) {
            throw new TypeError(`Expected a resource object with string values from ${url}`);
        }
        return values;
    },
}
