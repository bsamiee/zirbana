import assert from 'node:assert/strict';
import { spawn, type SpawnOptions } from 'node:child_process';
import { hash } from 'node:crypto';
import { once } from 'node:events';
import { createReadStream, existsSync, promises } from 'node:fs';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { basename, delimiter, join, resolve } from 'node:path';
import { text } from 'node:stream/consumers';
import { pipeline } from 'node:stream/promises';
import { test, type TestContext } from 'node:test';
import { pathToFileURL } from 'node:url';

// --- [OPERATIONS] -----------------------------------------------------------------------

async function execute([program, ...args]: readonly [string, ...string[]], options?: Pick<SpawnOptions, 'cwd' | 'env' | 'signal'>) {
    const child = spawn(program, args, { ...options, stdio: ['ignore', 'pipe', 'pipe'] });
    const [ended, stdout, stderr] = await Promise.all([once(child, 'close'), text(child.stdout), text(child.stderr)]);
    assert.deepEqual(ended, [0, null], `${program} ${args.join(' ')}\n${stdout}${stderr}`);
    return stdout;
}

// --- [COMPOSITION] ----------------------------------------------------------------------

const [artifacts, rid, version, ...extra] = process.argv.slice(2);
assert.ok(artifacts !== undefined && rid !== undefined && version !== undefined && extra.length === 0, 'Usage: node verify.ts ARTIFACTS RID VERSION');
const artifactRoot = resolve(artifacts);
const emitted = { schema: version, backend: 'tools' };
const reported = `zirbana ${version}`;
const nugetConfig = `<?xml version="1.0" encoding="utf-8"?>
<configuration>
  <packageSources>
    <clear />
    <add key="trial" value="feed" />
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
    public async Task EngineRunsFromTheTestOutput()
    {
        Assert.StartsWith(AppContext.BaseDirectory, Engine.Path);
        var result = await Engine.CaptureAsync(["--version"]);
        Assert.AreEqual((0, ${JSON.stringify(reported)}, ""), (result.ExitStatus.ExitCode, result.StandardOutput.TrimEnd(), result.StandardError));
    }
}
`;
const client = `import assert from 'node:assert/strict';
import { postgres } from 'zirbana';
import { Engine } from 'zirbana/engine';
import { FixtureError, fixture } from 'zirbana/test';

await assert.rejects(fixture(postgres(), { directory: './absent' }), (error: unknown) =>
    error instanceof FixtureError && error.reason._tag === 'Unstarted' &&
    error.cause instanceof Error && 'code' in error.cause && error.cause.code === 'ENOENT');

const { stdout, stderr, status, signal } = await new Engine().run(['emit']);
console.log(JSON.stringify({ document: JSON.parse(stdout), stderr, status, signal }));
`;

async function consumer(trial: TestContext, root: string, files: Readonly<Record<string, string>>) {
    const cwd = join(root, trial.name);
    await promises.mkdir(cwd);
    const HOME = join(cwd, 'home');
    await promises.mkdir(HOME);
    await Promise.all(Object.entries(files).map(([file, contents]) => promises.writeFile(join(cwd, file), contents)));
    const env = {
        HOME,
        PATH: process.env.PATH?.split(delimiter).filter((dir) => dir.length > 0 && !existsSync(join(dir, 'zirbana'))).join(delimiter),
        TMPDIR: root,
        DOTNET_ROOT: process.env.DOTNET_ROOT,
        DOTNET_NOLOGO: '1',
        DOTNET_CLI_TELEMETRY_OPTOUT: '1',
        DOTNET_CLI_USE_MSBUILD_SERVER: '0',
        MSBUILDDISABLENODEREUSE: '1',
        UseSharedCompilation: 'false',
        UV_PYTHON_DOWNLOADS: 'never',
    };
    const run = (...command: [string, ...string[]]) => execute(command, { cwd, env, signal: trial.signal });
    return { cwd, run };
}

await test(`release consumers on ${rid}`, { concurrency: 2, timeout: 30 * 60_000 }, async (suite) => {
    await using trial = await promises.mkdtempDisposable(join(tmpdir(), 'zirbana-release-'));
    await Promise.all([
        suite.test('JavaScript', { concurrency: true }, async (javascript) => {
            const npmTarballs = join(artifactRoot, 'npm-tarballs');
            const paths = (await Promise.all(['main', 'platforms'].map(async (folder) => {
                const directory = join(npmTarballs, folder);
                return (await promises.readdir(directory)).filter((name) => name.endsWith('.tgz')).map((name) => join(directory, name));
            }))).flat();
            await using registry = createServer();
            await once(registry.listen(0, '127.0.0.1'), 'listening');
            const address = registry.address();
            assert.ok(address !== null && typeof address !== 'string');
            const origin = `http://127.0.0.1:${address.port}`;
            const packages = await Array.fromAsync(paths, async (path) => {
                const manifest: { name: string; version: string } = JSON.parse(await execute(['tar', '-xOf', path, 'package/package.json'], { signal: javascript.signal }));
                const file = basename(path);
                const dist = { tarball: `${origin}/${file}`, integrity: `sha512-${hash('sha512', await promises.readFile(path), 'base64')}` };
                const metadata = JSON.stringify({ name: manifest.name, 'dist-tags': { latest: manifest.version }, versions: { [manifest.version]: { ...manifest, dist } } });
                return { name: manifest.name, file, metadata, path };
            });
            const routes = new Map<string, string | URL>(packages.flatMap(({ name, file, metadata, path }) => [[name, metadata], [file, pathToFileURL(path)]]));
            registry.on('request', (request, response) => {
                const body = routes.get(decodeURIComponent(new URL(request.url ?? '/', origin).pathname.slice(1)));
                switch (typeof body) {
                    case 'string':
                        response.writeHead(200, { 'content-type': 'application/json' }).end(body);
                        break;
                    case 'object':
                        response.writeHead(200, { 'content-type': 'application/octet-stream' });
                        void pipeline(createReadStream(body), response).catch(() => response.destroy());
                        break;
                    default:
                        response.writeHead(404).end();
                }
            });
            const files = {
                'backend.ts': "import { backend } from 'zirbana';\n\nexport default backend('tools');\n",
                'consumer.ts': client,
                'package.json': JSON.stringify({ private: true, type: 'module', dependencies: { zirbana: version } }),
                '.npmrc': `registry=${origin}/\n`,
            };
            const managers = [
                { name: 'npm', install: ['npm', 'install', '--ignore-scripts', '--no-audit', '--no-fund'], launch: ['npx', '--no', '--'] },
                { name: 'pnpm', install: ['pnpm', 'install', '--ignore-scripts'], launch: ['pnpm', 'exec'] },
            ] as const;
            await Promise.all(managers.map(({ name, install, launch }) => javascript.test(name, async (manager) => {
                const { cwd, run } = await consumer(manager, trial.path, files);
                await run(...install);
                const launcher = await promises.realpath(join(cwd, 'node_modules', 'zirbana', 'package.json'));
                const resolver = createRequire(launcher);
                const installed = packages.map(({ name }) => name).filter((name) => name.startsWith('@zirbana/cli-') &&
                    (resolver.resolve.paths(name) ?? []).some((directory) => existsSync(join(directory, name, 'package.json'))));
                assert.deepEqual(installed, [`@zirbana/cli-${process.platform}-${process.arch}`]);
                const [output, bound] = await Promise.all([run(...launch, 'zirbana', 'emit'), run(process.execPath, 'consumer.ts')]);
                assert.deepEqual(JSON.parse(output), emitted);
                assert.deepEqual(JSON.parse(bound), { document: emitted, stderr: '', status: 0, signal: null });
            })));
        }),
        suite.test('uv', async (python) => {
            const { cwd, run } = await consumer(python, trial.path, {
                'backend.py': 'from zirbana import backend\n\ntools = backend("tools")\n',
                'pyproject.toml': `[project]\nname = "consumer"\nversion = "0.0.0"\nrequires-python = ">=3.15"\ndependencies = ["zirbana==${version}"]\n\n[tool.uv]\nfind-links = ["wheels"]\nno-index = true\n`,
            });
            await promises.symlink(join(artifactRoot, `platform-${rid}`), join(cwd, 'wheels'));
            await run('uv', 'sync', '--no-build');
            assert.deepEqual(JSON.parse(await run('uv', 'run', '--no-sync', '.venv/bin/zirbana', 'emit')), emitted);
        }),
        suite.test('dotnet', async (dotnet) => {
            const app = 'zirbana-trial-backend.cs';
            const { cwd, run } = await consumer(dotnet, trial.path, { [app]: `#:package Zirbana@${version}\nreturn Run(args);\n`, 'nuget.config': nugetConfig });
            await promises.symlink(join(artifactRoot, 'nuget-packages'), join(cwd, 'feed'));
            await run('dotnet', 'build', app);
            assert.equal((await run('dotnet', 'run', '--file', app, '--no-build', '--', '--version')).trimEnd(), reported);
        }),
        suite.test('dotnet-test', async (dotnet) => {
            const { cwd, run } = await consumer(dotnet, trial.path, {
                'Trial.Tests.csproj': testProject,
                'EngineTests.cs': engineTests,
                'global.json': JSON.stringify({ test: { runner: 'Microsoft.Testing.Platform' } }),
                'nuget.config': nugetConfig,
            });
            await promises.symlink(join(artifactRoot, 'nuget-packages'), join(cwd, 'feed'));
            await run('dotnet', 'test', '--minimum-expected-tests', '1');
        }),
    ]);
});
