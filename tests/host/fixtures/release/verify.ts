import assert from 'node:assert/strict';
import { spawn, type SpawnOptions } from 'node:child_process';
import { hash } from 'node:crypto';
import { once } from 'node:events';
import { existsSync, promises } from 'node:fs';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { basename, delimiter, join, resolve } from 'node:path';
import { test } from 'node:test';

// --- [OPERATIONS] -----------------------------------------------------------------------

async function execute(program: string, args: readonly string[], options?: Pick<SpawnOptions, 'cwd' | 'env'>) {
    const child = spawn(program, args, { ...options, stdio: ['ignore', 'pipe', 'pipe'] });
    const [, lines, errors] = await Promise.all([once(child, 'close'), child.stdout.setEncoding('utf8').toArray(), child.stderr.setEncoding('utf8').toArray()]);
    const stdout = lines.join('');
    assert.equal(child.exitCode, 0, `${program} ${args.join(' ')}\n${stdout}${errors.join('')}`);
    return stdout;
}

async function archives(folder: string, suffix: string) {
    return (await promises.readdir(folder)).filter((name) => name.endsWith(suffix)).toSorted().map((name) => join(folder, name));
}

async function archive(folder: string, suffix: string) {
    const [only, ...more] = await archives(folder, suffix);
    assert.ok(only !== undefined && more.length === 0, `Expected one ${suffix} archive in ${folder}`);
    return only;
}

async function manifest(path: string) {
    const stdout = await execute('tar', ['-xOf', path, 'package/package.json']);
    const data: unknown = JSON.parse(stdout);
    assert.ok(typeof data === 'object' && data !== null && 'name' in data && typeof data.name === 'string' && 'version' in data && typeof data.version === 'string',
        `Expected a name and version in ${path}`);
    return { ...data, name: data.name, version: data.version };
}

// --- [COMPOSITION] ----------------------------------------------------------------------

const [artifacts, rid, version, ...extra] = process.argv.slice(2);
assert.ok(artifacts !== undefined && rid !== undefined && version !== undefined && extra.length === 0, 'Usage: node verify.ts ARTIFACTS RID VERSION');
const artifactRoot = resolve(artifacts);
const wheels = join(artifactRoot, `platform-${rid}`);
const feed = join(artifactRoot, 'nuget-packages');
const npmTarballs = join(artifactRoot, 'npm-tarballs');
const [launcher, wheel, nupkg, platformTarballs] = await Promise.all([
    archive(join(npmTarballs, 'main'), '.tgz'),
    archive(wheels, '.whl'),
    archive(feed, '.nupkg'),
    archives(join(npmTarballs, 'platforms'), '.tgz'),
]);
const [main, platforms] = await Promise.all([
    manifest(launcher),
    Promise.all(platformTarballs.map(async (path) => ({ path, data: await manifest(path) }))),
]);
assert.equal(main.version, version);
assert.ok(platforms.every(({ data }) => data.version === version), 'Expected the release version in every npm platform tarball');
assert.deepEqual('optionalDependencies' in main ? main.optionalDependencies : undefined,
    Object.fromEntries(platforms.map(({ data }) => [data.name, data.version])));

await test('release archive sizes', async () => {
    const files = [launcher, ...platformTarballs, wheel, nupkg];
    const sizes = await Promise.all(files.map(async (path) => [path, (await promises.stat(path)).size] as const));
    sizes.forEach(([path, bytes]) => { console.log(`${basename(path)}: ${bytes} bytes`); });
    assert.ok(sizes.every(([path, bytes]) => bytes <= (path === wheel ? 100_000_000 : path === nupkg ? 250_000_000 : Infinity)),
        'Expected the wheel and NuGet archive to fit their registry limits');
});

await using trial = await promises.mkdtempDisposable(join(tmpdir(), `${main.name}-`));
const home = join(trial.path, 'home');
const projects = join(trial.path, 'projects');
const path = process.env.PATH?.split(delimiter).filter((dir) => dir.length > 0 && !existsSync(join(dir, main.name))).join(delimiter);
const env = {
    PATH: path,
    TMPDIR: trial.path,
    DOTNET_ROOT: process.env.DOTNET_ROOT,
    DOTNET_NOLOGO: '1',
    DOTNET_CLI_TELEMETRY_OPTOUT: '1',
    DOTNET_CLI_USE_MSBUILD_SERVER: '0',
    MSBUILDDISABLENODEREUSE: '1',
    UseSharedCompilation: 'false',
    UV_PYTHON_DOWNLOADS: 'never',
};
await Promise.all([promises.mkdir(home), promises.symlink(wheels, join(trial.path, 'wheels')), promises.symlink(feed, join(trial.path, 'feed'))]);

await using registry = createServer();
await once(registry.listen(0, '127.0.0.1'), 'listening');
const address = registry.address();
assert.ok(address !== null && typeof address !== 'string');
const origin = `http://127.0.0.1:${address.port}`;
const routes = new Map<string, string | Buffer>((await Promise.all([{ path: launcher, data: main }, ...platforms].map(async ({ path, data }) => {
    const bytes = await promises.readFile(path);
    const file = basename(path);
    const dist = { tarball: `${origin}/${file}`, integrity: `sha512-${hash('sha512', bytes, 'base64')}` };
    const body = JSON.stringify({ name: data.name, 'dist-tags': { latest: version }, versions: { [version]: { ...data, dist } } });
    return [[data.name, body], [file, bytes]] as const;
}))).flat());
registry.on('request', (request, response) => {
    const body = routes.get(decodeURIComponent(new URL(request.url ?? '/', origin).pathname.slice(1)));
    response.writeHead(body === undefined ? 404 : 200, { 'content-type': typeof body === 'string' ? 'application/json' : 'application/octet-stream' }).end(body);
});

const definition = `import { backend } from '${main.name}';\n\nexport default backend('tools');\n`;
const packageJson = JSON.stringify({ private: true, type: 'module', dependencies: { [main.name]: version } });
const javascript = {
    'backend.ts': definition,
    'package.json': packageJson,
    '.npmrc': `registry=${origin}/\n`,
};
const emitted = (output: string) => { assert.deepEqual(JSON.parse(output), { schema: version, backend: 'tools' }); };
async function installedLauncher(output: string, cwd: string) {
    emitted(output);
    const launcherPath = await promises.realpath(join(cwd, 'node_modules', main.name, 'package.json'));
    const { resolve } = createRequire(launcherPath);
    const reachable = platforms.map(({ data }) => data.name).filter((name) =>
        (resolve.paths(name) ?? []).some((dir) => existsSync(join(dir, name, 'package.json'))));
    const native = platforms.filter(({ data }) =>
        'os' in data && Array.isArray(data.os) && data.os.length === 1 && data.os[0] === process.platform &&
        'cpu' in data && Array.isArray(data.cpu) && data.cpu.length === 1 && data.cpu[0] === process.arch);
    assert.equal(native.length, 1, `Expected one platform package for ${process.platform}/${process.arch}`);
    assert.deepEqual(reachable, native.map(({ data }) => data.name));
}

const pyproject = `[project]
name = "consumer"
version = "0.0.0"
requires-python = ">=3.15"

[dependency-groups]
dev = ["zirbana==${version}"]

[tool.uv]
find-links = ["../../wheels"]
no-index = true
`;
const nugetConfig = `<?xml version="1.0" encoding="utf-8"?>
<configuration>
  <packageSources>
    <clear />
    <add key="trial" value="../../feed" />
    <add key="nuget.org" value="https://api.nuget.org/v3/index.json" />
  </packageSources>
  <packageSourceMapping>
    <packageSource key="trial">
      <package pattern="Zirbana" />
    </packageSource>
    <packageSource key="nuget.org">
      <package pattern="*" />
    </packageSource>
  </packageSourceMapping>
</configuration>
`;
const testProject = `<Project Sdk="MSTest.Sdk/4.5.3">
  <PropertyGroup>
    <TargetFramework>net11.0</TargetFramework>
    <ImplicitUsings>enable</ImplicitUsings>
  </PropertyGroup>
  <ItemGroup>
    <PackageReference Include="Zirbana" Version="${version}" PrivateAssets="all" />
  </ItemGroup>
</Project>
`;
const engineTests = `using Zirbana;

namespace Trial.Tests;

[TestClass]
public sealed class EngineTests
{
    [TestMethod]
    public void EngineStartsFromTheTestOutput()
    {
        Assert.StartsWith(AppContext.BaseDirectory, Engine.Path);
        Assert.AreEqual(0, Engine.Run("--version"));
    }
}
`;
const app = 'zirbana-trial-backend.cs';
const managers: {
    name: string;
    files: Record<string, string>;
    install: [string, ...string[]];
    start: [string, ...string[]];
    verify?: (stdout: string, cwd: string) => void | Promise<void>;
}[] = [
    { name: 'npm', files: javascript, install: ['npm', 'install', '--ignore-scripts', '--no-audit', '--no-fund'], start: ['npx', '--no', '--', 'zirbana', 'emit'], verify: installedLauncher },
    { name: 'pnpm', files: javascript, install: ['pnpm', 'install', '--ignore-scripts'], start: ['pnpm', 'exec', 'zirbana', 'emit'], verify: installedLauncher },
    { name: 'uv', files: { 'backend.py': 'from zirbana import backend\n\ntools = backend("tools")\n', 'pyproject.toml': pyproject },
        install: ['uv', 'sync', '--no-build'], start: ['uv', 'run', '--no-sync', 'zirbana', 'emit'], verify: emitted },
    { name: 'dotnet', files: { [app]: `#:package Zirbana@${version}\nreturn Run(args);\n`, 'nuget.config': nugetConfig },
        install: ['dotnet', 'build', app], start: ['dotnet', 'run', '--file', app, '--no-build', '--', '--version'], verify: (output: string) => { assert.equal(output.trim(), `${main.name} ${version}`); } },
    { name: 'dotnet-test', files: { 'Trial.Tests.csproj': testProject, 'EngineTests.cs': engineTests,
        'global.json': JSON.stringify({ test: { runner: 'Microsoft.Testing.Platform' } }), 'nuget.config': nugetConfig },
        install: ['dotnet', 'build'], start: ['dotnet', 'test', '--no-build', '--minimum-expected-tests', '1'] },
];
await test(`release consumers on ${rid}`, { concurrency: 2 }, async (suite) => {
    await Promise.all(managers.map((manager) =>
        suite.test(manager.name, async (trial) => {
            const cwd = join(projects, manager.name);
            await promises.mkdir(cwd, { recursive: true });
            await Promise.all(Object.entries(manager.files).map(([file, contents]) => promises.writeFile(join(cwd, file), contents)));
            const run = async ([program, ...args]: [string, ...string[]]) => {
                const started = performance.now();
                const stdout = await execute(program, args, { cwd, env: { ...env, HOME: join(home, manager.name) } });
                trial.diagnostic(`${program} ${args.join(' ')} took ${((performance.now() - started) / 1000).toFixed(1)} s`);
                return stdout;
            };
            await run(manager.install);
            const output = await run(manager.start);
            await manager.verify?.(output, cwd);
        }),
    ));
});
