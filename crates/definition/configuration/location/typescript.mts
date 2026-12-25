import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { basename, dirname, join, relative, resolve } from "node:path";
import { argv, cwd, stdout } from "node:process";
import type { API, Diagnostic, Snapshot } from "typescript/sync";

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
    files: readonly string[];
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

class Compiler implements Disposable {
    readonly #typescript: typeof import("typescript/sync") & typeof import("typescript/fs");
    readonly #api: API;
    readonly #projects = new Map<string, Project>();
    readonly #offered = new Map<string, string>();
    #snapshot: Snapshot | undefined;

    constructor(entry: string) {
        const load = createRequire(entry);
        this.#typescript = { ...load("typescript/sync"), ...load("typescript/fs") };
        this.#api = new this.#typescript.API({ cwd: cwd() });
    }

    [Symbol.dispose](): void { this.#api.close(); }

    #read(config: string): Project {
        const accept = (faults: readonly Diagnostic[]) => {
            if (faults.length > 0) throw new Refusal(config, `is refused by TypeScript: ${this.#typescript.formatDiagnostics(faults, this.#api).trimEnd()}`);
        };
        const { error } = this.#api.readConfigFile(config);
        accept(error === undefined ? [] : [error]);
        const { errors, fileNames, options: { rootDir = "/" }, projectReferences = [], raw } = this.#api.parseConfigFile(config);
        accept(errors.filter(({ code }) => code !== 18003));
        const patterns = (raw as { include?: readonly string[] | null } | undefined)?.include ?? [];
        return {
            config,
            rootDir,
            files: fileNames,
            folders: [
                rootDir,
                ...["", ...patterns].map(pattern => resolve(dirname(config), pattern.replace("${configDir}", ".").replace(/[^/]*[*?].*/u, ""))),
                ...fileNames.map(name => dirname(name)),
            ],
            references: projectReferences.map(({ path }) => path.endsWith(".json") ? path : join(path, "tsconfig.json")),
        };
    }

    projects(configs: readonly string[]): ReadonlySet<Project> {
        const project = (config: string) => this.#projects.getOrInsertComputed(config, () => this.#read(config));
        const found = new Set(configs.map(project));
        for (const { references } of found) references.forEach(config => found.add(project(config)));
        return found;
    }

    offer(files: Iterable<string>): void {
        for (const file of files) this.#offered.set(file, "export {};");
    }

    files({ config }: Project): readonly string[] {
        this.#snapshot ??= this.#api.createSnapshot({
            openProjects: [...this.#projects.keys()],
            fileSystem: this.#typescript.createFileSystemLayer([...this.#offered], {
                removedPaths: [...this.#projects.values()].flatMap(({ files }) => files.filter(file => !file.endsWith(".json"))),
            }),
        });
        return this.#snapshot.getConfiguredProject(config)?.parsedCommandLine.fileNames ?? [];
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

function lineage(folder: string, path: string): readonly string[] {
    const names = relative(folder, path).split("/").filter(name => name !== "");
    return names[0] === ".." ? [] : [folder, ...names.map((_, depth) => join(folder, ...names.slice(0, depth + 1)))];
}

function place({ folder, file, configs }: App, compiler: Compiler): () => string {
    const stated = compiler.projects(configs.filter(config => !basename(config, ".json").includes(".")));
    const projects = [...stated.union(compiler.projects(configs))];
    const roots = [folder, ...projects.flatMap(({ folders }) => folders)].flatMap(path => lineage(folder, path));
    const offered = new Map(roots.map(root => [join(root, file), root]));
    compiler.offer(offered.keys());
    return () => {
        const compiled = new Map(projects.map(project => [project, new Set(compiler.files(project).flatMap(name => offered.get(name) ?? []))]));
        const candidates = (project: Project, held: ReadonlySet<string>) => [...held].map(root => {
            const sharing = projects.filter(other => other === project || compiled.get(other)?.has(root) === true);
            const excluding = sharing.find(({ rootDir }) => lineage(rootDir, root).length === 0);
            return { project, root, excluding, shared: sharing.length, nesting: lineage(folder, root).filter(parent => held.has(parent)).length };
        }).toSorted((left, right) => left.nesting - right.nesting || right.shared - left.shared);
        const tiers = [[...stated], projects.filter(project => !stated.has(project))].flatMap(group => [
            group.flatMap(project => candidates(project, compiled.get(project) ?? new Set())),
            group.flatMap(project => candidates(project, new Set(project.files.map(name => dirname(name)).filter(root => lineage(folder, root).length > 0)))),
        ]);
        const open = tiers.map(tier => tier.filter(({ excluding }) => excluding === undefined)).find(tier => tier.length > 0) ?? [];
        const [first] = open;
        if (first === undefined) {
            const { root, excluding } = tiers.flat()[0] ?? { root: folder, excluding: undefined };
            throw excluding === undefined
                ? new Refusal(projects[0]?.config ?? folder, `does not compile the generated file \`${join(root, file)}\``)
                : new Refusal(excluding.config, `sets rootDir \`${excluding.rootDir}\`, which holds no \`${join(root, file)}\``);
        }
        const firsts = [...Map.groupBy(open, ({ project }) => project).values()].flatMap(([choice]) => choice ?? []);
        if (!stated.has(first.project) && firsts.some(({ root }) => root !== first.root)) {
            const configs = firsts.map(({ project }) => project.config).join(", ");
            throw new Refusal(folder, `has several projects that could compile \`${file}\`: ${configs}. Reference them in a \`tsconfig.json\`, where the first one takes it`);
        }
        return first.root;
    };
}

function attempt<T>(run: () => T, otherwise: (reply: Reply) => T): T {
    try {
        return run();
    } catch (error) {
        return otherwise(error instanceof Refusal
            ? { Refused: { project: error.project, reason: error.message } }
            : { Unavailable: error instanceof Error ? error.message : String(error) });
    }
}

// --- [ENTRY_POINTS] --------------------------------------------------------------------

using session = new DisposableStack();
const compilers = new Map<string, Compiler>();
const [, root = cwd()] = argv;
const apps = JSON.parse(readFileSync(0, "utf8")) as readonly App[];
const pending = apps.map(app => attempt<() => Reply>(() => {
    const folder = resolve(app.folder);
    const entry = attempt(() => createRequire(join(root, "package.json")).resolve("typescript/sync", { paths: [folder, root] }), () => { throw new Error("TypeScript 7 is installed neither in the app nor in its workspace"); });
    const placed = place({ ...app, folder }, compilers.getOrInsertComputed(entry, () => session.use(new Compiler(entry))));
    return () => ({ Placed: placed() });
}, reply => () => reply));
stdout.write(JSON.stringify(pending.map(run => attempt(run, reply => reply))));
