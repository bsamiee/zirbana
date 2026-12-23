import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { argv, cwd, stdout } from "node:process";
import { pathToFileURL } from "node:url";
import type { FileSystemEntries } from "typescript/fs";
import type { Diagnostic, ParsedCommandLine } from "typescript/sync";

interface Request {
    folder: string;
    configs: readonly string[];
}

interface Placement {
    path: string;
    javascript: boolean;
}

type Failure =
    | { kind: "unavailable"; diagnostic: string }
    | { kind: "diagnostic"; config: string; diagnostic: string }
    | { kind: "ambiguous"; candidates: readonly string[] }
    | { kind: "excluded"; config: string; root: string; target: string };

class ProjectError extends Error {
    readonly reason: Failure;

    constructor(reason: Failure) {
        super(reason.kind);
        this.reason = reason;
    }
}

interface Config {
    options: { rootDir?: string | undefined };
    fileNames: readonly string[];
    projectReferences?: readonly { path: string }[] | undefined;
    raw?: unknown;
}

interface Compiler {
    load: (configs: readonly string[]) => readonly (readonly [string, Config])[];
    parse: (config: string, generated: string) => Config;
    close: () => void;
}

const missing = new Set(["MODULE_NOT_FOUND", "ERR_MODULE_NOT_FOUND", "ERR_PACKAGE_PATH_NOT_EXPORTED"]);
const applicationNames = new Set(["tsconfig.json", "tsconfig.app.json", "tsconfig.build.json", "jsconfig.json"]);

function find(directory: string, request: string): string | undefined {
    try {
        return createRequire(join(directory, "package.json")).resolve(request);
    } catch (error) {
        if (error instanceof Error && "code" in error && typeof error.code === "string" && missing.has(error.code)) return undefined;
        throw error;
    }
}

function within(root: string, path: string): boolean {
    const rest = relative(root, path);
    return rest !== ".." && !rest.startsWith(".." + sep) && !isAbsolute(rest);
}

function configPaths(raw: unknown, key: "include" | "files"): string[] {
    const value = typeof raw === "object" && raw !== null && key in raw ? (raw as Record<string, unknown>)[key] : undefined;
    return Array.isArray(value) ? value.filter((path): path is string => typeof path === "string") : [];
}

function sourceOverlay() {
    let file: string | undefined;
    const contains = (directory: string) => file !== undefined && file !== directory && within(directory, file);
    const entries = (directory: string): FileSystemEntries => {
        const actual = existsSync(directory) ? readdirSync(directory, { withFileTypes: true }) : [];
        const [name, ...rest] = file === undefined ? [] : relative(directory, file).split(sep);
        const files = new Set<string>();
        const directories = new Set<string>();
        const symlinks: string[] = [];
        for (const entry of actual) {
            const symbolic = entry.isSymbolicLink();
            const target = symbolic ? statSync(join(directory, entry.name), { throwIfNoEntry: false }) : entry;
            if (target?.isFile() === true) files.add(entry.name);
            if (target?.isDirectory() === true) directories.add(entry.name);
            if (symbolic && target !== undefined) symlinks.push(entry.name);
        }
        if (name !== undefined) (rest.length === 0 ? files : directories).add(name);
        return { files: [...files], directories: [...directories], symlinks };
    };
    const during = <T,>(generated: string, read: () => T): T => {
        file = generated;
        try {
            return read();
        } finally {
            file = undefined;
        }
    };
    return { contains, entries, during, includes: (path: string) => path === file };
}

function common(roots: readonly string[], fallback: string): string {
    const [first, ...remaining] = roots;
    return first === undefined ? fallback : remaining.reduce((held, next) => {
        let ancestor = held;
        while (!within(ancestor, next)) ancestor = dirname(ancestor);
        return ancestor;
    }, first);
}

function priority(config: string): number {
    const name = basename(config);
    return applicationNames.has(name) ? 0 : Number(/\.(?:test|spec|vitest|jest|eslint|storybook|node)(?:\.|$)/u.test(name)) + 1;
}

function placementRoots(folder: string, config: string, parsed: Config) {
    const directory = dirname(config);
    const rootDir = parsed.options.rootDir;
    const includes = rootDir === undefined ? configPaths(parsed.raw, "include")
        .map(pattern => pattern.split(/[?*]/u, 1)[0]?.replace(/[/\\]+$/u, "") ?? "")
        .filter(prefix => prefix !== "").map(prefix => resolve(directory, prefix))
        .filter(root => within(folder, root))
        .map(root => /\.[cm]?[jt]sx?$/u.test(root) ? dirname(root) : root) : [];
    const root = rootDir === undefined ? common(includes, directory) : resolve(directory, rootDir);
    return { root, candidates: new Set([within(root, folder) ? folder : root, ...includes]) };
}

function projects(request: Request, compiler: Compiler, javascript: boolean): ReadonlyMap<string, ReturnType<typeof placementRoots>> {
    const loaded = new Map<string, ReturnType<typeof placementRoots>>();
    const { folder, configs } = request;
    let pending = configs.filter(config => javascript || basename(config) !== "jsconfig.json").map(config => resolve(folder, config)).toSorted((left, right) => left.localeCompare(right));
    while (pending.length > 0) {
        pending = compiler.load([...new Set(pending)].filter(config => !loaded.has(config))).flatMap(([config, parsed]) => {
            loaded.set(config, placementRoots(folder, config, parsed));
            return (parsed.projectReferences ?? []).map(reference => {
                const path = resolve(dirname(config), reference.path);
                return path.endsWith(".json") ? path : join(path, "tsconfig.json");
            });
        });
    }
    return loaded;
}

function placement(request: Request, compiler: Compiler): Placement {
    const { folder, configs } = request;
    const javascript = configs.every(config => basename(config) === "jsconfig.json");
    const resource = (root: string) => join(root, javascript ? "zirbana/resources.js" : "zirbana/resources.ts");
    const loaded = projects(request, compiler, javascript);
    const owns = (config: string, root: string) => {
        const file = resource(root);
        const { fileNames, raw } = compiler.parse(config, file);
        return fileNames.some(name => resolve(folder, name) === file)
            || (configPaths(raw, "files").length > 0 && fileNames.some(name => within(root, resolve(folder, name))));
    };
    const depth = (root: string) => relative(folder, root).split(sep).filter(Boolean).length;
    const owners = [...loaded].flatMap(([config, { candidates }]) => [...candidates]
        .filter(root => within(folder, root) && owns(config, root)).map(root => ({ config, root, priority: priority(config), depth: depth(root) })));
    const sorted = owners.toSorted((left, right) => left.priority - right.priority || right.depth - left.depth);
    const winner = sorted[0];
    const peers = new Map(sorted.filter(owner => owner.priority === winner?.priority && owner.depth === winner.depth).map(({ root, config }) => [root, config]));
    if (peers.size > 1) throw new ProjectError({ kind: "ambiguous", candidates: [...peers.values()] });
    const path = resource(winner?.root ?? folder);
    for (const [config, { root }] of loaded) {
        const owner = owners.some(candidate => candidate.config === config && candidate.priority <= (winner?.priority ?? candidate.priority));
        if (!within(root, path) && (owner || compiler.parse(config, path).fileNames.some(name => resolve(folder, name) === path))) {
            throw new ProjectError({ kind: "excluded", config, root, target: path });
        }
    }
    const first = loaded.keys().next();
    if (winner === undefined && first.done !== true) {
        throw new ProjectError({ kind: "diagnostic", config: first.value, diagnostic: "The project does not compile the generated file " + path });
    }
    return { path, javascript };
}

async function compiler(entry: string, filesystem: string): Promise<Compiler> {
    const [{ API, all, formatDiagnostics }, { serverFS }] = await Promise.all([
        import(pathToFileURL(entry).href) as Promise<typeof import("typescript/sync")>,
        import(pathToFileURL(filesystem).href) as Promise<typeof import("typescript/fs")>,
    ]);
    const overlay = sourceOverlay();
    const os: typeof serverFS.useOS = serverFS.useOS;
    const api = new API({
        cwd: cwd(),
        fs: {
            directoryExists: directory => overlay.contains(directory) || os,
            fileExists: file => overlay.includes(file) || os,
            readFile: file => overlay.includes(file) ? "export {};" : os,
            getAccessibleEntries: directory => overlay.contains(directory) ? overlay.entries(directory) : os,
            realpath: os, stat: os, writeFile: serverFS.noop, removeFile: serverFS.noop,
        },
    });
    const result = (config: string, parsed: ParsedCommandLine, error?: Diagnostic) => {
        const faults = error === undefined ? parsed.errors.filter(fault => fault.code !== 18003) : [error];
        if (faults.length > 0) throw new ProjectError({ kind: "diagnostic", config, diagnostic: formatDiagnostics(faults, api) });
        return parsed;
    };
    const loaded = new Map<string, Config>();
    const placed = new Map<string, Config>();
    return {
        load: configs => {
            const read = api.batch(...configs.filter(config => !loaded.has(config)).map(function* (config) {
                const [read, parsed] = yield* all(api.readConfigFile.gen(config), api.parseConfigFile.gen(config));
                return [config, result(config, parsed, read.error)] as const;
            }));
            for (const [config, parsed] of read) loaded.set(config, parsed);
            return configs.flatMap(config => {
                const parsed = loaded.get(config);
                return parsed === undefined ? [] : [[config, parsed] as const];
            });
        },
        parse: (config, generated) => {
            const program = JSON.stringify([config, generated]);
            const parsed = placed.get(program) ?? overlay.during(generated, () => result(config, api.parseConfigFile(config)));
            placed.set(program, parsed);
            return parsed;
        },
        close: () => { api[Symbol.dispose](); },
    };
}

async function evaluate(requests: readonly Request[], compilerRoot: string) {
    const compilers = new Map<string, Promise<Compiler>>();
    const session = (entry: string, open: () => Promise<Compiler>) => {
        const held = compilers.get(entry);
        if (held !== undefined) return held;
        const started = open();
        compilers.set(entry, started);
        return started;
    };
    const discover = (folder: string) => new Set([folder, compilerRoot]).values().map(directory => {
        const entry = find(directory, "typescript/sync");
        const filesystem = find(directory, "typescript/fs");
        return entry === undefined || filesystem === undefined ? undefined : session(entry, () => compiler(entry, filesystem));
    }).find(available => available !== undefined);

    try {
        const replies = await Promise.allSettled(requests.map(async request => {
            try {
                const open = discover(request.folder);
                if (open === undefined) {
                    throw new ProjectError({ kind: "unavailable", diagnostic: "No TypeScript compiler is available to evaluate " + request.configs.join(", ") });
                }
                return { ok: placement(request, await open) };
            } catch (error) {
                if (error instanceof ProjectError) return { err: error.reason };
                throw error;
            }
        }));
        return replies.map(reply => {
            if (reply.status === "fulfilled") return reply.value;
            throw new Error("TypeScript project discovery failed", { cause: reply.reason });
        });
    } finally {
        const sessions = await Promise.allSettled(compilers.values());
        for (const compiler of sessions) {
            if (compiler.status === "fulfilled") compiler.value.close();
        }
    }
}

const requests = JSON.parse(readFileSync(0, "utf8")) as readonly Request[];
stdout.write(JSON.stringify(await evaluate(requests, argv[1] ?? cwd())));
