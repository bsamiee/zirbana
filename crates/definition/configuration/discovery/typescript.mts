import { createRequire } from "node:module";
import { basename, dirname, join, relative, resolve } from "node:path";
import { argv, cwd, stdout } from "node:process";

// --- [TYPES] ---------------------------------------------------------------------------

type Reply = { Located: Located } | { Refused: { project: string; reason: string } } | { Unavailable: string };

interface Located {
    folder: string;
    importsSource: boolean;
    incompleteConfig: string | undefined;
}

interface Project {
    config: string;
    checksScripts: boolean;
    importsSource: boolean;
    composite: boolean;
    rootDir: string;
    folders: readonly string[];
    sources: readonly string[];
    references: readonly string[];
    including: (file: string, folders: readonly string[]) => readonly string[];
}

class Refusal extends Error {
    declare cause: string;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

function lineage(folder: string, path: string): readonly string[] {
    const names = relative(folder, path).split("/").filter(name => name !== "");
    return names[0] === ".." ? [] : [folder, ...names.map((_, depth) => join(folder, ...names.slice(0, depth + 1)))];
}

function containsPath(folder: string, path: string): boolean {
    const entry = relative(folder, path);
    return entry !== ".." && !entry.startsWith("../");
}

function installed(folder: string, workspace: string): string {
    try {
        return createRequire(join(workspace, "package.json")).resolve("typescript/sync", { paths: [folder, workspace] });
    } catch {
        throw new Error("7.1 or later must be installed in the app or its workspace");
    }
}

function projectReader(entry: string): (config: string) => Project {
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
            getAccessibleEntries: folder => {
                const { files = [], directories = [] } = Object.groupBy(offered?.get(folder) ?? [], path => offered?.has(path) === true ? "directories" : "files");
                return offered === undefined ? serverFS.useOS : { files: files.map(path => basename(path)), directories: directories.map(path => basename(path)), symlinks: undefined };
            },
            readFile: serverFS.useOS,
            realpath: serverFS.useOS,
            removeFile: serverFS.useOS,
            stat: serverFS.useOS,
            writeFile: serverFS.useOS,
        },
    });
    return config => read.getOrInsertComputed(config, () => {
        const { errors, fileNames, options: { allowImportingTsExtensions, checkJs = false, composite = false, rewriteRelativeImportExtensions, rootDir = "/" }, projectReferences = [], raw } = api.parseConfigFile(config);
        const faults = [api.readConfigFile(config).error ?? [], errors].flat().filter(({ code }) => code !== 18002 && code !== 18003);
        if (faults.length > 0) throw new Refusal(`is refused by TypeScript: ${formatDiagnostics(faults, api).trimEnd()}`, { cause: config });
        const { include } = (raw ?? {}) as { include?: readonly string[] | null };
        return {
            config,
            checksScripts: checkJs,
            importsSource: allowImportingTsExtensions === true || rewriteRelativeImportExtensions === true,
            composite,
            rootDir,
            folders: [rootDir, ...(include ?? []).map(pattern => resolve(dirname(config), pattern.replace("${configDir}", ".").replace(/[^/]*[*?].*/u, "")))],
            sources: [...new Set(fileNames.map(name => dirname(name)))],
            references: projectReferences.map(({ path }) => path.endsWith(".json") ? path : join(path, "tsconfig.json")),
            including: (file, folders) => {
                offered = Map.groupBy(new Set(folders.flatMap(folder => lineage("/", join(folder, file)).slice(1))), path => dirname(path));
                const compiled = new Set<string>(api.parseConfigFile(config).fileNames);
                offered = undefined;
                return folders.filter(folder => compiled.has(join(folder, file)));
            },
        };
    });
}

function* projects(configs: readonly string[], readProject: (config: string) => Project): Generator<Project, void> {
    const scheduled = new Set(configs);
    for (const config of scheduled) {
        const project = readProject(config);
        yield project;
        for (const reference of project.references) scheduled.add(reference);
    }
}

function locate(file: string, folder: string, configs: readonly string[], readProject: (config: string) => Project): Located {
    const own = configs.map(config => readProject(config));
    const offers = [
        (known: Project) => known.including(file, [folder, ...[known, ...own].flatMap(({ folders }) => folders), ...known.sources].flatMap(path => lineage(folder, path))),
        (known: Project) => known.sources.filter(source => containsPath(folder, source)),
    ];
    const main = configs.filter(config => !basename(config, ".json").includes("."));
    const best = (known: Project, offer: (known: Project) => readonly string[]): readonly (readonly [string, string])[] => {
        const roots = [...new Set(offer(known))].filter(root => containsPath(known.rootDir, root));
        const importers = own.flatMap(({ composite, including, rootDir }) => (composite ? including(file, roots) : roots).filter(root => containsPath(rootDir, root)));
        const uses = Map.groupBy(importers, root => root);
        return roots.toSorted((left, right) => (uses.get(right)?.length ?? 0) - (uses.get(left)?.length ?? 0)).slice(0, 1).map(root => [root, known.config]);
    };
    const choices = (stated: readonly string[], limit: number) =>
        offers.values().map(offer => projects(stated, readProject).flatMap(known => best(known, offer)).take(limit).toArray()).find(({ length }) => length > 0);
    const found = new Map(choices(main, 1) ?? choices(configs, Infinity));
    if (found.size > 1) {
        const names = [...found.values()].join(", ");
        throw new Refusal(`has several projects that could compile \`${file}\`: ${names}. Reference them in a \`tsconfig.json\`, where the first one takes it`, { cause: folder });
    }
    const [[root, config] = []] = found;
    const outside = own.find(known => root === undefined && dirname(known.config) === folder && !containsPath(known.rootDir, folder));
    if (outside !== undefined) throw new Refusal(`sets rootDir \`${outside.rootDir}\`, which holds no \`${join(folder, file)}\``, { cause: outside.config });
    const project = config === undefined ? undefined : readProject(config);
    const importsSource = project?.importsSource ?? own.every(known => known.importsSource);
    return { folder: root ?? folder, importsSource, incompleteConfig: project?.checksScripts === true && !importsSource ? config : undefined };
}

function answer([, workspace, file, folder, ...configs]: [string, string, string, string, ...string[]]): Reply {
    try {
        return { Located: locate(file, folder, configs, projectReader(installed(folder, workspace))) };
    } catch (error) {
        return error instanceof Refusal ? { Refused: { project: error.cause, reason: error.message } } : { Unavailable: (error as Error).message };
    }
}

// --- [ENTRY_POINTS] --------------------------------------------------------------------

stdout.write(JSON.stringify(answer(argv as Parameters<typeof answer>[0])));
