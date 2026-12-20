import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { createReadStream, promises } from 'node:fs';
import type { Server } from 'node:http';
import { basename, join } from 'node:path';
import { text } from 'node:stream/consumers';
import { pipeline } from 'node:stream/promises';
import { pathToFileURL } from 'node:url';

export async function serve(registry: Server, root: string, read: (path: string) => Promise<string>) {
    const paths = (await Promise.all(['main', 'platforms'].map(async (folder) => {
        const directory = join(root, folder);
        return (await promises.readdir(directory)).filter((name) => name.endsWith('.tgz')).map((name) => join(directory, name));
    }))).flat();
    await once(registry.listen(0, '127.0.0.1'), 'listening');
    const address = registry.address();
    assert.ok(address !== null && typeof address !== 'string');
    const origin = `http://127.0.0.1:${address.port}`;
    const packages = await Array.fromAsync(paths, async (path) => {
        const manifest: unknown = JSON.parse(await read(path));
        assert.ok(typeof manifest === 'object' && manifest !== null);
        assert.ok('name' in manifest && typeof manifest.name === 'string');
        assert.ok('version' in manifest && typeof manifest.version === 'string');
        const file = basename(path);
        const digest = createHash('sha512').setEncoding('base64');
        const [, integrity] = await Promise.all([pipeline(createReadStream(path), digest), text(digest)]);
        const dist = { tarball: `${origin}/${file}`, integrity: `sha512-${integrity}` };
        const metadata = JSON.stringify({ name: manifest.name, 'dist-tags': { latest: manifest.version }, versions: { [manifest.version]: { ...manifest, dist } } });
        return { name: manifest.name, file, metadata, path };
    });
    const routes = new Map<string, string | URL>(packages.flatMap(({ name, file, metadata, path }) => [[name, metadata], [file, pathToFileURL(path)]]));
    registry.on('request', (request, response) => {
        const body = routes.get(decodeURIComponent(new URL(request.url ?? '/', origin).pathname.slice(1)));
        if (body === undefined) response.writeHead(404).end();
        else if (typeof body === 'string') response.writeHead(200, { 'content-type': 'application/json' }).end(body);
        else {
            response.writeHead(200, { 'content-type': 'application/octet-stream' });
            void pipeline(createReadStream(body), response).catch(() => response.destroy());
        }
    });
    return { origin, packages: packages.map(({ name }) => name) };
}
