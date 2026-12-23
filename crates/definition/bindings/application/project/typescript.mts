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
    parse: (config: string) => Config;
    close?: () => void;
}

interface DirectoryReader {
    (directory: string, extensions?: readonly string[], excludes?: readonly string[], includes?: readonly string[], depth?: number): string[];
}

interface LegacyHost {
    fileExists: (path: string) => boolean;
    readFile: (path: string) => string | undefined;
    readDirectory: DirectoryReader;
    realpath?: (path: string) => string;
    useCaseSensitiveFileNames: boolean;
}

interface LegacyCompiler {
    sys: LegacyHost;
    matchFiles?: (
        path: string, extensions: readonly string[] | undefined, excludes: readonly string[] | undefined,
        includes: readonly string[] | undefined, caseSensitive: boolean, directory: string, depth: number | undefined,
        getEntries: (directory: string) => FileSystemEntries, realpath: (path: string) => string,
    ) => string[];
    formatDiagnostics: (
        diagnostics: readonly { code: number }[], host: { getCanonicalFileName: (path: string) => string; getCurrentDirectory: () => string; getNewLine: () => string },
    ) => string;
    readConfigFile: (config: string, readFile: LegacyHost["readFile"]) => { config: unknown; error?: { code: number } };
    parseJsonConfigFileContent: (
        input: unknown, host: LegacyHost, directory: string, options: undefined, config: string,
    ) => Config & { errors: readonly { code: number }[] };
}

const missing = new Set(["MODULE_NOT_FOUND", "ERR_MODULE_NOT_FOUND", "ERR_PACKAGE_PATH_NOT_EXPORTED"]);
const applicationNames = new Set(["tsconfig.json", "tsconfig.app.json", "tsconfig.build.json", "jsconfig.json"]);
const identity = (value: string) => value;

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
    const parsed = (generated: string, config: string, compiler: Compiler) => {
        file = generated;
        try {
            return compiler.parse(config);
        } finally {
            file = undefined;
        }
    };
    return { contains, entries, parsed, includes: (path: string) => path === file };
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

function placement(request: Request, compiler: Compiler, overlay: ReturnType<typeof sourceOverlay>): Placement {
    const { folder, configs } = request;
    const javascript = configs.every(config => basename(config) === "jsconfig.json");
    const resource = (root: string) => join(root, javascript ? "zirbana/resources.js" : "zirbana/resources.ts");
    const loaded = projects(request, compiler, javascript);
    const owns = (config: string, root: string) => {
        const file = resource(root);
        const { fileNames, raw } = overlay.parsed(file, config, compiler);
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
        if (!within(root, path) && (owner || overlay.parsed(path, config, compiler).fileNames.some(name => resolve(folder, name) === path))) {
            throw new ProjectError({ kind: "excluded", config, root, target: path });
        }
    }
    const first = loaded.keys().next();
    if (winner === undefined && first.done !== true) {
        throw new ProjectError({ kind: "diagnostic", config: first.value, diagnostic: "The project does not compile the generated file " + path });
    }
    return { path, javascript };
}

async function native(entry: string, filesystem: string, overlay: ReturnType<typeof sourceOverlay>): Promise<Compiler> {
    const [{ API, all, formatDiagnostics }, { serverFS }] = await Promise.all([
        import(pathToFileURL(entry).href) as Promise<typeof import("typescript/sync")>,
        import(pathToFileURL(filesystem).href) as Promise<typeof import("typescript/fs")>,
    ]);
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
    return {
        load: configs => api.batch(...configs.map(function* (config) {
            const [read, parsed] = yield* all(api.readConfigFile.gen(config), api.parseConfigFile.gen(config));
            return [config, result(config, parsed, read.error)] as const;
        })),
        parse: config => result(config, api.parseConfigFile(config)),
        close: () => { api[Symbol.dispose](); },
    };
}

async function legacy(entry: string, overlay: ReturnType<typeof sourceOverlay>): Promise<Compiler> {
    const { default: ts } = await import(pathToFileURL(entry).href) as { default: LegacyCompiler };
    const { sys, matchFiles } = ts;
    const host: LegacyHost = {
        ...sys,
        fileExists: file => overlay.includes(file) || sys.fileExists(file),
        readFile: file => overlay.includes(file) ? "export {};" : sys.readFile(file),
        readDirectory: (path, extensions, excludes, includes, depth) => overlay.contains(path) && matchFiles !== undefined
            ? matchFiles(path, extensions, excludes, includes, sys.useCaseSensitiveFileNames, cwd(), depth, directory => overlay.entries(directory), sys.realpath ?? identity)
            : sys.readDirectory(path, extensions, excludes, includes, depth),
    };
    const inputs = new Map<string, unknown>();
    const report = (config: string, diagnostics: readonly { code: number }[]) => {
        if (diagnostics.length > 0) {
            const diagnostic = ts.formatDiagnostics(diagnostics, { getCanonicalFileName: identity, getCurrentDirectory: cwd, getNewLine: () => "\n" });
            throw new ProjectError({ kind: "diagnostic", config, diagnostic });
        }
    };
    const parse = (config: string) => {
        const parsed = ts.parseJsonConfigFileContent(inputs.get(config), host, dirname(config), undefined, config);
        report(config, parsed.errors.filter(fault => fault.code !== 18003));
        return parsed;
    };
    return { parse, load: configs => configs.map(config => {
        const { config: input, error } = ts.readConfigFile(config, host.readFile);
        report(config, error === undefined ? [] : [error]);
        inputs.set(config, input);
        return [config, parse(config)];
    }) };
}

async function evaluate(requests: readonly Request[], compilerRoot: string) {
    const overlay = sourceOverlay();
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
        if (entry !== undefined && filesystem !== undefined) return session(entry, () => native(entry, filesystem, overlay));
        const script = find(directory, "typescript");
        return script === undefined ? undefined : session(script, () => legacy(script, overlay));
    }).find(available => available !== undefined);

    try {
        const replies = await Promise.allSettled(requests.map(async request => {
            try {
                const compiler = discover(request.folder);
                if (compiler === undefined) {
                    throw new ProjectError({ kind: "unavailable", diagnostic: "No TypeScript compiler is available to evaluate " + request.configs.join(", ") });
                }
                return { ok: placement(request, await compiler, overlay) };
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
            if (compiler.status === "fulfilled") compiler.value.close?.();
        }
    }
}

const requests = JSON.parse(readFileSync(0, "utf8")) as readonly Request[];
stdout.write(JSON.stringify(await evaluate(requests, argv[1] ?? cwd())));
