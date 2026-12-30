import { once } from 'node:events';
import { readFileSync } from 'node:fs';
import { createSecureServer, createServer } from 'node:http2';
import { argv } from 'node:process';
import { setTimeout } from 'node:timers/promises';

// --- [OPERATIONS] ----------------------------------------------------------------------

const varint = (value) => value < 128n ? [Number(value)] : [Number(value & 127n) | 128, ...varint(value >> 7n)];

const frame = (message) => {
    const head = Buffer.alloc(5);
    head.writeUInt32BE(message.length, 1);
    return Buffer.concat([head, message]);
};

const items = {
    Get: () => [9007199254740993n],
    Watch: () => Iterator.from({ count: -1n, next() { return { done: false, value: this.count += 1n }; } }),
};

const handle = async (stream, { ':path': path }) => {
    const item = Buffer.concat(await stream.toArray()).subarray(5);
    const counts = items[path.split('/stock.v1.Stock/')[1]]?.();
    const status = counts === undefined ? ['12', 'no such method'] : item.includes('none') ? ['5', 'none'] : ['0', ''];
    stream.on('error', () => {});
    stream.on('wantTrailers', () => { stream.sendTrailers({ 'grpc-status': status[0], 'grpc-message': status[1] }); });
    stream.respond({ ':status': 200, 'content-type': 'application/grpc' }, { waitForTrailers: true });
    if (status[0] === '0') {
        for (const count of counts) {
            if (stream.destroyed) return;
            stream.write(frame(Buffer.concat([item, Buffer.from([0x10, ...varint(count)])])));
            await setTimeout(1);
        }
    }
    stream.end();
};

// --- [ENTRY_POINTS] --------------------------------------------------------------------

const [, , cert, key] = argv;
const servers = [createServer(), createSecureServer({ cert: readFileSync(cert), key: readFileSync(key) })];
const ports = await Promise.all(servers.map(async (server) => {
    await once(server.on('stream', handle).listen(0, 'localhost'), 'listening');
    return server.address().port;
}));
console.log(JSON.stringify(ports));
