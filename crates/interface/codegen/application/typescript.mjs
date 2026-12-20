import { createRequire } from "node:module";
import { existsSync, readdirSync } from "node:fs";
import { dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { pathToFileURL } from "node:url";

const [compilerRoot, ...configNames] = process.argv.slice(1);
const folder = process.cwd();
const resolveFrom = directory => createRequire(join(directory, "package.json"));
const compiler = request => {
    try {
        return resolveFrom(folder).resolve(request);
    } catch (error) {
        if (error.code !== "MODULE_NOT_FOUND") throw error;
        return resolveFrom(compilerRoot).resolve(request);
    }
};
const { API, formatDiagnostics } = await import(pathToFileURL(compiler("typescript/sync")).href);
const { serverFS } = await import(pathToFileURL(compiler("typescript/fs")).href);
const virtual = new Set();
const children = directory => [...virtual].filter(file => file.startsWith(directory + sep))
    .map(file => relative(directory, file).split(sep));
const os = serverFS.useOS;
using api = new API({
    cwd: folder,
    fs: {
        directoryExists: directory => children(directory).length > 0 || os,
        fileExists: file => virtual.has(file) || os,
        readFile: file => virtual.has(file) ? "" : os,
        getAccessibleEntries: directory => {
            const added = children(directory);
            if (added.length === 0) return os;
            const entries = existsSync(directory) ? readdirSync(directory, { withFileTypes: true }) : [];
            return {
                files: [...new Set([...entries.filter(entry => entry.isFile()).map(entry => entry.name), ...added.filter(parts => parts.length === 1).map(([name]) => name)])],
                directories: [...new Set([...entries.filter(entry => entry.isDirectory()).map(entry => entry.name), ...added.filter(parts => parts.length > 1).map(([name]) => name)])],
                symlinks: entries.filter(entry => entry.isSymbolicLink()).map(entry => entry.name),
            };
        },
        realpath: os, stat: os, writeFile: os, removeFile: os,
    },
});
const inside = (root, path) => {
    const rest = relative(root, path);
    return rest !== ".." && !rest.startsWith(".." + sep) && !isAbsolute(rest);
};
const resource = root => join(root, "zirbana/resources.ts");
const projects = new Map();
function parse(config) {
    const parsed = api.parseConfigFile(config);
    const faults = parsed.errors.filter(error => error.code !== 18003);
    if (faults.length) throw new Error(config + "\n" + formatDiagnostics(faults, api));
    return parsed;
}
function visit(config) {
    if (projects.has(config)) return;
    const { error } = api.readConfigFile(config);
    if (error) throw new Error(config + "\n" + formatDiagnostics([error], api));
    const parsed = parse(config);
    const root = parsed.options.rootDir ?? dirname(config);
    projects.set(config, root);
    for (const reference of parsed.projectReferences ?? []) {
        visit(reference.path.endsWith(".json") ? reference.path : join(reference.path, "tsconfig.json"));
    }
}
for (const name of configNames.sort()) visit(resolve(folder, name));
const owners = [...projects].filter(([config, root]) => {
    if (!inside(folder, root)) return false;
    const file = resource(root);
    virtual.add(file);
    const { fileNames, raw } = parse(config);
    virtual.delete(file);
    return fileNames.includes(file) || (raw.files?.length > 0 && fileNames.some(input => inside(root, input)));
});
const place = owners.reduce((selected, [, root]) =>
    root.split(sep).length > selected.split(sep).length ? root : selected, folder);
const file = resource(place);
virtual.add(file);
for (const [config, root] of projects) {
    const owns = owners.some(([owner]) => owner === config);
    if (!inside(root, file) && (owns || parse(config).fileNames.includes(file))) {
        throw new Error(`${config} states rootDir ${root}, which holds no ${file}`);
    }
}
process.stdout.write(JSON.stringify(file));
