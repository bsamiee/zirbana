import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { basename, dirname, join, relative, resolve } from "node:path";
import { argv, cwd, stdout } from "node:process";
import type { Diagnostic } from "typescript/sync";

// --- [TYPES] ---------------------------------------------------------------------------

interface App {
    folder: string;
    file: string;
    configs: readonly string[];
}

type Reply = { Placed: string } | { Refused: { project: string; reason: string } } | { Unavailable: string };

interface Project {
    config: string;
    rootDir: string;
    composite: boolean;
    folders: readonly string[];
    references: readonly string[];
}

class Refusal extends Error {
    readonly project: string;

    constructor(project: string, reason: string) {
        super(reason);
        this.project = project;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

function attempt<T>(run: () => T, otherwise: (error: unknown) => T): T {
    try {
        return run();
    } catch (error) {
        return otherwise(error);
    }
}

function lineage(folder: string, path: string): readonly string[] {
    const names = relative(folder, path).split("/").filter(name => name !== "");
    return names[0] === ".." ? [] : [folder, ...names.map((_, depth) => join(folder, ...names.slice(0, depth + 1)))];
}

function installed(folder: string, workspace: string): string {
    const { resolve: find } = createRequire(join(workspace, "package.json"));
    const paths = [folder, workspace];
    return attempt(() => find("typescript/sync", { paths }), () => {
        const held = attempt(() => (JSON.parse(readFileSync(find("typescript/package.json", { paths }), "utf8")) as { version: string }).version, () => "none");
        throw new Error(`7.1 or later must be installed in the app or its workspace, and ${held} is`);
    });
}

function entries(offered: ReadonlyMap<string, readonly string[]>, folder: string) {
    const { files = [], directories = [] } = Object.groupBy(offered.get(folder) ?? [], path => offered.has(path) ? "directories" : "files");
    return { files: files.map(path => basename(path)), directories: directories.map(path => basename(path)), symlinks: undefined };
}

function compiler(entry: string) {
    const load = createRequire(entry);
    const { API, formatDiagnostics } = load("typescript/sync") as typeof import("typescript/sync");
    const { serverFS } = load("typescript/fs") as typeof import("typescript/fs");
    const read = new Map<string, Project>();
    let offered: ReadonlyMap<string, readonly string[]> | undefined;

    const api = new API({
        cwd: cwd(),
        fs: {
            directoryExists: serverFS.useOS,
            fileExists: serverFS.useOS,
            getAccessibleEntries: folder => offered === undefined ? serverFS.useOS : entries(offered, folder),
            readFile: serverFS.useOS,
            realpath: serverFS.useOS,
            removeFile: serverFS.useOS,
            stat: serverFS.useOS,
            writeFile: serverFS.useOS,
        },
    });
    const parsed = (config: string, files?: Iterable<string>) => {
        offered = files && Map.groupBy(new Set([...files].flatMap(file => lineage("/", file).slice(1))), path => dirname(path));
        return api.parseConfigFile(config);
    };
    const project = (config: string) => read.getOrInsertComputed(config, () => {
        const accept = (faults: readonly Diagnostic[]) => {
            if (faults.length > 0) throw new Refusal(config, `is refused by TypeScript: ${formatDiagnostics(faults, api).trimEnd()}`);
        };
        const { error } = api.readConfigFile(config);
        accept(error === undefined ? [] : [error]);
        const { errors, options: { composite = false, rootDir = "/" }, projectReferences = [], raw } = parsed(config, []);
        accept(errors.filter(({ code }) => code !== 18002 && code !== 18003));
        const { include } = (raw ?? {}) as { include?: readonly string[] | null };
        return {
            config,
            rootDir,
            composite,
            folders: [rootDir, ...(include ?? []).map(pattern => resolve(dirname(config), pattern.replace("${configDir}", ".").replace(/[^/]*[*?].*/u, "")))],
            references: projectReferences.map(({ path }) => path.endsWith(".json") ? path : join(path, "tsconfig.json")),
        };
    });
    return {
        project,
        sources: ({ config }: Project): readonly string[] => [...new Set(parsed(config).fileNames.map(name => dirname(name)))],
        including({ config }: Project, file: string, folders: readonly string[]): readonly string[] {
            const wanted = new Map(folders.map(folder => [join(folder, file), folder]));
            return parsed(config, wanted.keys()).fileNames.flatMap(name => wanted.get(name) ?? []);
        },
        [Symbol.dispose](): void { api.close(); },
    };
}

function* projects(configs: readonly string[], project: (config: string) => Project): Generator<Project, void> {
    const found = new Set(configs);
    for (const config of found) {
        yield project(config);
        for (const reference of project(config).references) found.add(reference);
    }
}

function place({ folder, file, configs }: App, { project, sources, including }: ReturnType<typeof compiler>): string {
    const own = configs.map(config => project(config));
    const main = configs.filter(config => !basename(config, ".json").includes("."));
    const within = (paths: readonly string[]) => paths.flatMap(path => lineage(folder, path));
    const answers = new Map<Project, readonly string[]>();
    const included = (known: Project) => answers.getOrInsertComputed(known, () => {
        const stated = including(known, file, [folder, ...within([...own, known].flatMap(({ folders }) => folders))]);
        return stated.length > 0 ? stated : including(known, file, within(sources(known)));
    });
    const beside = (known: Project) => sources(known).filter(source => lineage(folder, source).length > 0);
    const allows = ({ rootDir }: Project, root: string) => lineage(rootDir, root).length > 0;
    const importers = (root: string) => own.filter(known => allows(known, root) && (!known.composite || included(known).includes(root))).length;
    const choices = (stated: readonly string[], roots: (known: Project) => readonly string[]) => projects(stated, project).flatMap(known => {
        const [root] = roots(known).filter(candidate => allows(known, candidate)).toSorted((left, right) => importers(right) - importers(left));
        return root === undefined ? [] : [{ config: known.config, root }];
    });

    const [taken] = [included, beside].values().flatMap(roots => choices(main, roots));
    if (taken !== undefined) return taken.root;
    const variants = [included, beside].values().map(roots => choices(configs, roots).toArray()).find(({ length }) => length > 0) ?? [];
    const [choice, other] = new Set(variants.map(({ root }) => root));
    if (other !== undefined) {
        const names = variants.map(({ config }) => config).join(", ");
        throw new Refusal(folder, `has several projects that could compile \`${file}\`: ${names}. Reference them in a \`tsconfig.json\`, where the first one takes it`);
    }
    if (choice !== undefined || configs.every(config => dirname(config) !== folder)) return choice ?? folder;
    const outside = projects(configs, project).find(known => included(known).length > 0);
    throw outside === undefined
        ? new Refusal([...main, ...configs][0] ?? folder, `does not compile the generated file \`${join(folder, file)}\``)
        : new Refusal(outside.config, `sets rootDir \`${outside.rootDir}\`, which holds no \`${join(folder, file)}\``);
}

// --- [ENTRY_POINTS] --------------------------------------------------------------------

using session = new DisposableStack();
const compilers = new Map<string, ReturnType<typeof compiler>>();
const [, workspace = cwd()] = argv;
const apps = JSON.parse(readFileSync(0, "utf8")) as readonly App[];
const replies = apps.map(app => attempt<Reply>(() => {
    const entry = installed(app.folder, workspace);
    return { Placed: place(app, compilers.getOrInsertComputed(entry, () => session.use(compiler(entry)))) };
}, error => error instanceof Refusal
    ? { Refused: { project: error.project, reason: error.message } }
    : { Unavailable: error instanceof Error ? error.message : String(error) }));
stdout.write(JSON.stringify(replies));
