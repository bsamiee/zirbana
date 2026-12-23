import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { argv, cwd, stdout } from "node:process";
import type { FileSystemCallbacks, FileSystemEntries, serverFS as ServerFS } from "typescript/fs";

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
    rootDir: string | undefined;
    raw: unknown;
    references: readonly string[];
    listed: readonly string[];
}

interface Compiler {
    load: (configs: readonly string[]) => readonly (readonly [string, Config])[];
    generate: (files: Iterable<string>) => void;
    compiles: (config: string, file: string) => boolean;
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
    const { rootDir, raw, listed } = parsed;
    const includes = rootDir === undefined ? configPaths(raw, "include")
        .map(pattern => pattern.split(/[?*]/u, 1)[0]?.replace(/[/\\]+$/u, "") ?? "")
        .filter(prefix => prefix !== "").map(prefix => resolve(directory, prefix))
        .filter(root => within(folder, root))
        .map(root => /\.[cm]?[jt]sx?$/u.test(root) ? dirname(root) : root) : [];
    const root = rootDir === undefined ? common(includes, directory) : resolve(directory, rootDir);
    return { root, listed, candidates: new Set([within(root, folder) ? folder : root, ...includes].filter(candidate => within(folder, candidate))) };
}

function projects({ folder, configs }: Request, compiler: Compiler, javascript: boolean): ReadonlyMap<string, ReturnType<typeof placementRoots>> {
    const loaded = new Map<string, ReturnType<typeof placementRoots>>();
    let pending = configs.filter(config => javascript || basename(config) !== "jsconfig.json").map(config => resolve(folder, config)).toSorted((left, right) => left.localeCompare(right));
    while (pending.length > 0) {
        pending = compiler.load([...new Set(pending)].filter(config => !loaded.has(config))).flatMap(([config, parsed]) => {
            loaded.set(config, placementRoots(folder, config, parsed));
            return parsed.references;
        });
    }
    return loaded;
}

function placement(folder: string, loaded: ReturnType<typeof projects>, compiler: Compiler, resource: (root: string) => string): string {
    const depth = (root: string) => relative(folder, root).split(sep).filter(Boolean).length;
    const owners = [...loaded].flatMap(([config, { candidates, listed }]) => [...candidates]
        .filter(root => compiler.compiles(config, resource(root)) || listed.some(name => within(root, name)))
        .map(root => ({ config, root, priority: priority(config), depth: depth(root) })));
    const sorted = owners.toSorted((left, right) => left.priority - right.priority || right.depth - left.depth);
    const winner = sorted[0];
    const peers = new Map(sorted.filter(owner => owner.priority === winner?.priority && owner.depth === winner.depth).map(({ root, config }) => [root, config]));
    if (peers.size > 1) throw new ProjectError({ kind: "ambiguous", candidates: [...peers.values()] });
    const path = resource(winner?.root ?? folder);
    for (const [config, { root }] of loaded) {
        const owner = owners.some(candidate => candidate.config === config && candidate.priority <= (winner?.priority ?? candidate.priority));
        if (!within(root, path) && (owner || compiler.compiles(config, path))) throw new ProjectError({ kind: "excluded", config, root, target: path });
    }
    const first = loaded.keys().next();
    if (winner === undefined && first.done !== true) {
        throw new ProjectError({ kind: "diagnostic", config: first.value, diagnostic: "The project does not compile the generated file " + path });
    }
    return path;
}

function overlay(serverFS: typeof ServerFS) {
    const os: typeof serverFS.useOS = serverFS.useOS;
    const generated = new Set<string>();
    const folders = new Map<string, Set<string>>();
    const entries = (directory: string, added: ReadonlySet<string>): FileSystemEntries => {
        const listed = (existsSync(directory) ? readdirSync(directory, { withFileTypes: true }) : []).map(entry => {
            const symbolic = entry.isSymbolicLink();
            return { name: entry.name, symbolic, target: symbolic ? statSync(join(directory, entry.name), { throwIfNoEntry: false }) : entry };
        });
        const named = (file: boolean) => [...new Set([
            ...listed.filter(({ target }) => (file ? target?.isFile() : target?.isDirectory()) === true).map(({ name }) => name),
            ...added.values().filter(name => generated.has(join(directory, name)) === file),
        ])];
        return { files: named(true), directories: named(false), symlinks: listed.filter(({ symbolic, target }) => symbolic && target !== undefined).map(({ name }) => name) };
    };
    const generate = (files: Iterable<string>) => {
        for (const file of files) {
            generated.add(file);
            for (let child = file, parent = dirname(child); parent !== child; [child, parent] = [parent, dirname(parent)]) {
                folders.getOrInsertComputed(parent, () => new Set()).add(basename(child));
            }
        }
    };
    const fs: FileSystemCallbacks = {
        directoryExists: directory => folders.has(directory) || os,
        fileExists: file => generated.has(file) || os,
        readFile: file => generated.has(file) ? "export {};" : os,
        getAccessibleEntries: directory => {
            const added = folders.get(directory);
            return added === undefined ? os : entries(directory, added);
        },
        realpath: os, stat: os, writeFile: serverFS.noop, removeFile: serverFS.noop,
    };
    return { generated, generate, fs };
}

function compiler(entry: string, session: DisposableStack): Compiler {
    const load = createRequire(entry);
    const { API, formatDiagnostics } = load("typescript/sync") as typeof import("typescript/sync");
    const { generated, generate, fs } = overlay((load("typescript/fs") as typeof import("typescript/fs")).serverFS);
    const api = session.use(new API({ cwd: cwd(), fs }));
    const configs = new Map<string, Config | ProjectError>();
    const compiled = new Map<string, ReadonlySet<string>>();
    const read = (wanted: readonly string[]) => {
        const parses = api.batch(...wanted.map(function* (config) {
            const { error } = yield* api.readConfigFile.gen(config);
            return { config, error, parsed: error === undefined ? yield* api.parseConfigFile.gen(config) : undefined };
        }));
        for (const { config, error, parsed } of parses) {
            const faults = [...error === undefined ? [] : [error], ...parsed?.errors ?? []].filter(fault => fault.code !== 18003);
            configs.set(config, parsed === undefined || faults.length > 0 ? new ProjectError({ kind: "diagnostic", config, diagnostic: formatDiagnostics(faults, api) }) : {
                rootDir: parsed.options.rootDir,
                raw: parsed.raw,
                references: (parsed.projectReferences ?? []).map(({ path }) => resolve(dirname(config), path)).map(path => path.endsWith(".json") ? path : join(path, "tsconfig.json")),
                listed: configPaths(parsed.raw, "files").length > 0 ? parsed.fileNames : [],
            });
        }
    };
    return {
        generate,
        load: wanted => {
            read(wanted.filter(config => !configs.has(config)));
            return wanted.flatMap(config => {
                const held = configs.get(config);
                if (held instanceof ProjectError) throw held;
                return held === undefined ? [] : [[config, held] as const];
            });
        },
        compiles: (config, file) => compiled.getOrInsertComputed(config, () => generated.intersection(new Set<string>(api.parseConfigFile(config).fileNames))).has(file),
    };
}

function answer<T>(run: () => T): { ok: T } | { err: Failure } {
    try {
        return { ok: run() };
    } catch (error) {
        if (error instanceof ProjectError) return { err: error.reason };
        throw error;
    }
}

function evaluate(requests: readonly Request[], compilerRoot: string): readonly ({ ok: Placement } | { err: Failure })[] {
    using session = new DisposableStack();
    const compilers = new Map<string, Compiler>();
    return requests.map(request => answer(() => {
        const { configs } = request;
        const folder = resolve(request.folder);
        const javascript = configs.every(config => basename(config) === "jsconfig.json");
        const file = javascript ? "zirbana/resources.js" : "zirbana/resources.ts";
        const entry = find(folder, "typescript/sync") ?? find(compilerRoot, "typescript/sync");
        if (entry === undefined) throw new ProjectError({ kind: "unavailable", diagnostic: "No TypeScript compiler is available to evaluate " + configs.join(", ") });
        const opened = compilers.getOrInsertComputed(entry + file, () => compiler(entry, session));
        const loaded = projects({ folder, configs }, opened, javascript);
        const resource = (root: string) => join(root, file);
        opened.generate([folder, ...loaded.values().flatMap(({ candidates }) => candidates)].map(root => resource(root)));
        return () => ({ path: placement(folder, loaded, opened, resource), javascript });
    })).map(prepared => "ok" in prepared ? answer(prepared.ok) : prepared);
}

const requests = JSON.parse(readFileSync(0, "utf8")) as readonly Request[];
stdout.write(JSON.stringify(evaluate(requests, argv[1] ?? cwd())));
