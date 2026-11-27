import { app, backend, dotnet, files, image, node, python, rust, setting } from 'zirbana';

const mode = setting('batch');
const name = setting('api');
const tileSize = setting('512');
const siteUrl = setting('<url>');

export default backend('studio', {
    apps: [
        app('ingest', python('./apps/ingest', { build: ['uv', 'run', 'compile'], cache: ['.cache/compile'], env: { INGEST_MODE: mode } }), { settings: { mode } }),
        app('api', dotnet('./apps/api/Api.csproj', { build: ['dotnet', 'publish', '-c', 'Release'], cache: ['obj'], env: { API_NAME: name } }), { settings: { name } }),
        app('tiler', rust('./apps/tiler', { bin: 'tiler', build: ['cargo', 'build', '--release', '--bin', 'tiler'], cache: ['target'], env: { TILE_SIZE: tileSize } }), {
            settings: { tileSize },
        }),
        app('docs', files('dist', node('./apps/docs', { build: ['pnpm', 'run', 'docs'], cache: ['.astro'], env: { SITE_URL: siteUrl } })), { settings: { siteUrl } }),
        app('legacy', image('ghcr.io/studio/legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08')),
    ],
});
