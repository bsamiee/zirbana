import { existsSync, readFileSync, readdirSync, realpathSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { argv, cwd, stdout } from "node:process";
import type { FileSystemCallbacks, FileSystemEntries, serverFS as ServerFS } from "typescript/fs";

interface Request {
    folder: string;
    file: string;
    javascript: boolean;
    configs: readonly string[];
}

interface Placement {
    root: string;
}

interface Failure {
    project: string;
    reason: string;
    unavailable: boolean;
}

class ProjectError extends Error {
    readonly failure: Failure;

    constructor(project: string, reason: string, unavailable = false) {
        super(reason);
        this.failure = { project, reason, unavailable };
    }
}

interface Config {
    rootDir: string | undefined;
    raw: unknown;
    references: readonly string[];
}

interface Compiler {
    load: (configs: readonly string[]) => readonly (readonly [string, Config])[];
    generate: (files: Iterable<string>) => void;
    compiles: (config: string, file: string) => boolean;
}

const missing = new Set(["MODULE_NOT_FOUND", "ERR_MODULE_NOT_FOUND", "ERR_PACKAGE_PATH_NOT_EXPORTED"]);
const applicationNames = new Set(["tsconfig.json", "tsconfig.app.json", "tsconfig.build.json", "jsconfig.json"]);

function pathKey(path: string): string {
    const normalized = resolve(path);
    return sep === "\\" ? normalized.toLowerCase() : normalized;
}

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

function expandConfigDir(directory: string, pattern: string): string {
    if (pattern === "${configDir}") return directory;
    if (pattern.startsWith("${configDir}/") || pattern.startsWith("${configDir}\\")) return join(directory, pattern.slice(13));
    return pattern;
}

function includeRoot(directory: string, pattern: string): string | undefined {
    const expanded = expandConfigDir(directory, pattern);
    const wildcard = expanded.search(/[?*]/u);
    if (wildcard >= 0) return resolve(directory, expanded.slice(0, wildcard).replace(/[^/\\]+$/u, ""));
    if (expanded === "") return undefined;
    const target = resolve(directory, expanded);
    const entry = statSync(target, { throwIfNoEntry: false });
    if (entry?.isFile() === true) return dirname(target);
    return entry === undefined && /\.(?:[cm]?[jt]sx?|json)$/u.test(target) ? dirname(target) : target;
}

function fileRoot(directory: string, file: string): string | undefined {
    const expanded = expandConfigDir(directory, file);
    return expanded === "" ? undefined : dirname(resolve(directory, expanded));
}

function referencePath(target: string): string {
    const entry = statSync(target, { throwIfNoEntry: false });
    if (entry?.isDirectory() === true) return join(target, "tsconfig.json");
    return entry === undefined && !target.endsWith(".json") ? join(target, "tsconfig.json") : target;
}

function common(roots: readonly string[], fallback: string): string {
    const [first, ...remaining] = roots;
    return first === undefined ? fallback : remaining.reduce((held, next) => {
        let ancestor = held;
        while (!within(ancestor, next)) {
            const parent = dirname(ancestor);
            if (parent === ancestor) return fallback;
            ancestor = parent;
        }
        return ancestor;
    }, first);
}

function priority(config: string): number {
    const name = basename(config);
    return applicationNames.has(name) ? 0 : Number(/\.(?:test|spec|vitest|jest|eslint|storybook|node)(?:\.|$)/u.test(name)) + 1;
}

function placementRoots(folder: string, config: string, parsed: Config) {
    const directory = dirname(config);
    const { rootDir, raw } = parsed;
    const included = rootDir === undefined ? configPaths(raw, "include")
        .map(pattern => includeRoot(directory, pattern))
        .filter((root): root is string => root !== undefined && within(folder, root)) : [];
    const listed = rootDir === undefined && included.length === 0 ? configPaths(raw, "files")
        .map(file => fileRoot(directory, file))
        .filter((root): root is string => root !== undefined && within(folder, root)) : [];
    const roots = included.length > 0 ? included : listed;
    const root = rootDir === undefined ? common(roots, directory) : resolve(directory, rootDir);
    return { root, candidates: new Set([within(root, folder) ? folder : root, ...roots].filter(candidate => within(folder, candidate))) };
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
    const owners = [...loaded].flatMap(([config, { candidates }]) => [...candidates]
        .filter(root => compiler.compiles(config, resource(root)))
        .map(root => ({ config, root, priority: priority(config), depth: depth(root) })));
    const sorted = owners.toSorted((left, right) => left.priority - right.priority || right.depth - left.depth);
    const winner = sorted[0];
    const peers = new Map(sorted.filter(owner => owner.priority === winner?.priority && owner.depth === winner.depth).map(({ root, config }) => [root, config]));
    if (peers.size > 1) throw new ProjectError(folder, "has several candidate projects: " + [...peers.values()].join(", "));
    const path = resource(winner?.root ?? folder);
    for (const [config, { root }] of loaded) {
        const owner = owners.some(candidate => candidate.config === config && candidate.priority <= (winner?.priority ?? candidate.priority));
        if (!within(root, path) && (owner || compiler.compiles(config, path))) throw new ProjectError(config, `sets rootDir \`${root}\`, which holds no \`${path}\``);
    }
    const first = loaded.keys().next();
    if (winner === undefined && first.done !== true) {
        throw new ProjectError(first.value, `does not compile the generated file \`${path}\``);
    }
    return winner?.root ?? folder;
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
            ...added.values().filter(name => generated.has(pathKey(join(directory, name))) === file),
        ])];
        return { files: named(true), directories: named(false), symlinks: listed.filter(({ symbolic, target }) => symbolic && target !== undefined).map(({ name }) => name) };
    };
    const generate = (files: Iterable<string>) => {
        for (const raw of files) {
            const file = resolve(raw);
            generated.add(pathKey(file));
            for (let child = file, parent = dirname(child); parent !== child; [child, parent] = [parent, dirname(parent)]) {
                folders.getOrInsertComputed(pathKey(parent), () => new Set()).add(basename(child));
            }
        }
    };
    const fs: FileSystemCallbacks = {
        directoryExists: directory => folders.has(pathKey(directory)) || os,
        fileExists: file => generated.has(pathKey(file)) || os,
        readFile: file => generated.has(pathKey(file)) ? "export {};" : os,
        getAccessibleEntries: directory => {
            const normalized = resolve(directory);
            const added = folders.get(pathKey(normalized));
            return added === undefined ? os : entries(normalized, added);
        },
        realpath: os, stat: os, writeFile: serverFS.noop, removeFile: serverFS.noop,
    };
    return { generate, fs };
}

function compiler(entry: string, session: DisposableStack): Compiler {
    const load = createRequire(entry);
    const { API, formatDiagnostics } = load("typescript/sync") as typeof import("typescript/sync");
    const { generate, fs } = overlay((load("typescript/fs") as typeof import("typescript/fs")).serverFS);
    const api = session.use(new API({ cwd: cwd(), fs }));
    const configs = new Map<string, Config | ProjectError>();
    const rootFiles = new Map<string, ReadonlySet<string>>();
    const programFiles = new Map<string, ReadonlySet<string>>();
    const read = (wanted: readonly string[]) => {
        const parses = api.batch(...wanted.map(function* (config) {
            const { error } = yield* api.readConfigFile.gen(config);
            return { config, error, parsed: error === undefined ? yield* api.parseConfigFile.gen(config) : undefined };
        }));
        for (const { config, error, parsed } of parses) {
            const faults = [...error === undefined ? [] : [error], ...parsed?.errors ?? []].filter(fault => fault.code !== 18003);
            configs.set(config, parsed === undefined || faults.length > 0 ? new ProjectError(config, "is refused by TypeScript: " + formatDiagnostics(faults, api)) : {
                rootDir: parsed.options.rootDir === undefined ? undefined : resolve(dirname(config), parsed.options.rootDir),
                raw: parsed.raw,
                references: (parsed.projectReferences ?? []).map(({ path }) => referencePath(path)),
            });
        }
    };
    const compiles = (config: string, file: string): boolean => {
        const target = resolve(file);
        const key = pathKey(target);
        const roots = rootFiles.getOrInsertComputed(config, () => new Set(api.parseConfigFile(config).fileNames.map(name => pathKey(name))));
        if (roots.has(key)) return true;
        if (roots.size === 0) return false;
        const members = programFiles.getOrInsertComputed(config, () => {
            const snapshot = session.use(api.createSnapshot({ openProjects: [config] }));
            const names = snapshot.getConfiguredProject(config)?.program.getSourceFileNames() ?? [];
            return new Set(names.map(name => pathKey(name)));
        });
        return members.has(key) || (existsSync(target) && members.has(pathKey(realpathSync(target))));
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
        compiles,
    };
}

function answer<T>(run: () => T): { ok: T } | { err: Failure } {
    try {
        return { ok: run() };
    } catch (error) {
        if (error instanceof ProjectError) return { err: error.failure };
        throw error;
    }
}

function evaluate(requests: readonly Request[], compilerRoot: string): readonly ({ ok: Placement } | { err: Failure })[] {
    using session = new DisposableStack();
    const compilers = new Map<string, Compiler>();
    return requests.map(request => answer(() => {
        const { configs, file, javascript } = request;
        const folder = resolve(request.folder);
        const entry = find(folder, "typescript/sync") ?? find(compilerRoot, "typescript/sync");
        if (entry === undefined) throw new ProjectError(folder, "no TypeScript compiler is installed to evaluate " + configs.join(", "), true);
        const opened = compilers.getOrInsertComputed(entry + "\0" + file, () => compiler(entry, session));
        const loaded = projects({ folder, configs }, opened, javascript);
        const resource = (root: string) => join(root, file);
        opened.generate([folder, ...loaded.values().flatMap(({ candidates }) => candidates)].map(root => resource(root)));
        return () => ({ root: placement(folder, loaded, opened, resource) });
    })).map(prepared => "ok" in prepared ? answer(prepared.ok) : prepared);
}

const requests = JSON.parse(readFileSync(0, "utf8")) as readonly Request[];
stdout.write(JSON.stringify(evaluate(requests, argv[1] ?? cwd())));
