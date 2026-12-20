import assert from 'node:assert/strict';
import { spawn, type SpawnOptions } from 'node:child_process';
import { existsSync, promises } from 'node:fs';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { delimiter, join, resolve } from 'node:path';
import { text } from 'node:stream/consumers';
import { test, type TestContext } from 'node:test';
import { serve } from './registry.ts';

// --- [OPERATIONS] -----------------------------------------------------------------------

async function execute([program, ...args]: readonly [string, ...string[]], options?: Pick<SpawnOptions, 'cwd' | 'env' | 'signal'>) {
    const child = spawn(program, args, { ...options, stdio: ['ignore', 'pipe', 'pipe'] });
    const closed = Promise.withResolvers<[number | null, NodeJS.Signals | null]>();
    let failure: Error | undefined;
    child.on('error', (cause) => { failure ??= cause; });
    child.once('close', (...ended) => {
        if (failure === undefined) closed.resolve(ended);
        else closed.reject(failure);
    });
    const [ended, stdout, stderr] = await Promise.all([closed.promise, text(child.stdout), text(child.stderr)]);
    assert.deepEqual(ended, [0, null], `${program} ${args.join(' ')}\n${stdout}${stderr}`);
    return { stdout, stderr };
}

// --- [COMPOSITION] ----------------------------------------------------------------------

const [artifacts, rid, version, ...extra] = process.argv.slice(2);
assert.ok(artifacts !== undefined && rid !== undefined && version !== undefined && extra.length === 0, 'Usage: node verify.ts ARTIFACTS RID VERSION');
const artifactRoot = resolve(artifacts);
const platform = join(artifactRoot, `platform-${rid}`);
const executable = join(platform, 'zirbana');
const emitted = { document: { schema: version, backend: 'tools' }, stderr: 'loaded tools declaration\n' };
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
const engineTests = `using System.Diagnostics;
using Zirbana;

namespace Trial.Tests;

[TestClass]
public sealed class EngineTests
{
    [TestMethod]
    public async Task EngineRunsFromTheTestOutput()
    {
        var path = Engine.Path;
        Assert.StartsWith(AppContext.BaseDirectory, path);
        Assert.AreEqual(0, Process.Run("cmp", [path, ${JSON.stringify(executable)}]).ExitCode);
        var result = await Engine.CaptureAsync(["--version"]);
        Assert.AreEqual((0, ${JSON.stringify(reported)}, ""), (result.ExitStatus.ExitCode, result.StandardOutput.TrimEnd(), result.StandardError));
    }
}
`;
const javascriptConsumer = `import assert from 'node:assert/strict';
import { postgres } from 'zirbana';
import { Engine } from 'zirbana/engine';
import { FixtureError, fixture } from 'zirbana/test';

const engine = new Engine();
await assert.rejects(fixture(postgres(), { directory: './absent' }), (error: unknown) =>
    error instanceof FixtureError && error.reason._tag === 'Unstarted' && error.reason.binary === engine.path &&
    error.cause instanceof Error && 'code' in error.cause && error.cause.code === 'ENOENT');

console.log(JSON.stringify({ path: engine.path, ...await engine.run(['emit']) }));
`;
const pythonConsumer = `import json
from shutil import which

from zirbana.engine import Engine

result = Engine().run("emit")
print(json.dumps({
    "path": which("zirbana"),
    "status": result.returncode,
    "stdout": result.stdout.decode(),
    "stderr": result.stderr.decode(),
}))
`;

async function consumer(trial: TestContext, root: string, files: Readonly<Record<string, string>>, environment?: NodeJS.ProcessEnv) {
    const cwd = join(root, trial.name);
    const HOME = join(cwd, 'home');
    await promises.mkdir(HOME, { recursive: true });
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
        ...environment,
    };
    const run = (...command: [string, ...string[]]) => execute(command, { cwd, env, signal: trial.signal });
    return { cwd, run };
}

function document({ stdout, stderr }: { stdout: string; stderr: string }) {
    const document: unknown = JSON.parse(stdout);
    return { document, stderr };
}

function installedEngine(stdout: string, signal: boolean): string {
    const result: unknown = JSON.parse(stdout);
    assert.ok(typeof result === 'object' && result !== null);
    assert.ok('path' in result && typeof result.path === 'string');
    assert.ok('stdout' in result && typeof result.stdout === 'string');
    assert.ok('stderr' in result && typeof result.stderr === 'string');
    const { path, stdout: output, stderr, ...exit } = result;
    assert.deepEqual(exit, signal ? { status: 0, signal: null } : { status: 0 });
    assert.deepEqual(document({ stdout: output, stderr }), emitted);
    return path;
}

async function javascriptPackages(javascript: TestContext, root: string) {
    await using registry = createServer();
    const { origin, packages } = await serve(registry, join(artifactRoot, 'npm-tarballs'), async (path) =>
        (await execute(['tar', '-xOf', path, 'package/package.json'], { signal: javascript.signal })).stdout);
    const files = {
        'backend.ts': "import { backend } from 'zirbana';\n\nconsole.error('loaded tools declaration');\nexport default backend('tools');\n",
        'consumer.ts': javascriptConsumer,
        'package.json': JSON.stringify({ private: true, type: 'module', dependencies: { zirbana: version } }),
        '.npmrc': `registry=${origin}/\n`,
    };
    const managers: { name: string; install: [string, ...string[]]; launch: [string, ...string[]] }[] = [
        { name: 'npm', install: ['npm', 'install', '--no-audit', '--no-fund'], launch: ['npm', '--loglevel=error', 'exec', '--no', '--'] },
        { name: 'pnpm', install: ['pnpm', 'install'], launch: ['pnpm', 'exec'] },
    ];
    await Promise.all(managers.map(({ name, install, launch }) => javascript.test(name, async (manager) => {
        const { cwd, run } = await consumer(manager, root, files);
        await run(...install);
        const launcher = await promises.realpath(join(cwd, 'node_modules', 'zirbana', 'package.json'));
        const resolver = createRequire(launcher);
        const installed = packages.filter((name) => name.startsWith('@zirbana/cli-') &&
            (resolver.resolve.paths(name) ?? []).some((directory) => existsSync(join(directory, name, 'package.json'))));
        assert.deepEqual(installed, [`@zirbana/cli-${process.platform}-${process.arch}`]);
        assert.deepEqual(document(await run(...launch, 'zirbana', 'emit')), emitted);
        const path = installedEngine((await run(process.execPath, 'consumer.ts')).stdout, true);
        await run('cmp', executable, path);
    })));
}

await test(`release consumers on ${rid}`, { concurrency: 2, timeout: 30 * 60_000 }, async (suite) => {
    await using trial = await promises.mkdtempDisposable(join(tmpdir(), 'zirbana-release-'));
    await Promise.all([
        suite.test('JavaScript', { concurrency: true }, (javascript) => javascriptPackages(javascript, trial.path)),
        suite.test('uv', async (python) => {
            const { cwd, run } = await consumer(python, trial.path, {
                'backend.py': 'import sys\nfrom zirbana import backend\n\nprint("loaded tools declaration", file=sys.stderr)\ntools = backend("tools")\n',
                'consumer.py': pythonConsumer,
                'pyproject.toml': `[project]\nname = "consumer"\nversion = "0.0.0"\nrequires-python = ">=3.15"\ndependencies = ["zirbana==${version}"]\n\n[tool.uv]\nfind-links = ["wheels"]\nno-index = true\n`,
            });
            await promises.symlink(platform, join(cwd, 'wheels'));
            await run('uv', 'sync', '--no-build');
            assert.deepEqual(document(await run('uv', 'run', '--no-sync', 'zirbana', 'emit')), emitted);
            const path = installedEngine((await run('uv', 'run', '--no-sync', 'python', 'consumer.py')).stdout, false);
            await run('cmp', executable, path);
        }),
        suite.test('dotnet', async (dotnet) => {
            const app = 'zirbana-trial-backend.cs';
            const { cwd, run } = await consumer(dotnet, trial.path, { [app]: `#:package Zirbana@${version}\nreturn Run(args);\n`, 'nuget.config': nugetConfig });
            await promises.symlink(join(artifactRoot, 'nuget-packages'), join(cwd, 'feed'));
            await run('dotnet', 'build', app);
            assert.deepEqual(await run('dotnet', 'run', '--file', app, '--no-build', '--', '--version'), { stdout: `${reported}\n`, stderr: '' });
        }),
        suite.test('dotnet-test', async (dotnet) => {
            await using pipes = await promises.mkdtempDisposable('/tmp/zirbana-');
            const { cwd, run } = await consumer(dotnet, trial.path, {
                'Trial.Tests.csproj': testProject,
                'EngineTests.cs': engineTests,
                'global.json': JSON.stringify({ test: { runner: 'Microsoft.Testing.Platform' } }),
                'nuget.config': nugetConfig,
            }, { TESTINGPLATFORM_PIPE_DIRECTORY: pipes.path });
            await promises.symlink(join(artifactRoot, 'nuget-packages'), join(cwd, 'feed'));
            await run('dotnet', 'test', '--minimum-expected-tests', '1');
        }),
    ]);
});
