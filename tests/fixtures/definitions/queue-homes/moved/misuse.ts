import { backend, container, daemon, environment, instance, place, postgres, queue, receive, route, type Supervision } from 'zirbana';
import { bills, host, store } from './parts.ts';

export const accepted = [
    daemon('sync', { command: ['sync'], after: [daemon('net', { command: ['net'] })] }),
];

export const refused = [
    // @ts-expect-error a process apart from its app
    route({ port: 3000 }),
    // @ts-expect-error a process apart from its app
    place({ port: 3000 }, { on: host }),
    // @ts-expect-error a process its app lacks
    route(store.processes.worker),
    // @ts-expect-error a queue without a name
    receive(queue()),
    // @ts-expect-error a queue as a database
    receive(bills, { database: bills }),
    // @ts-expect-error a queue as a database
    queue({ database: bills }),
    // @ts-expect-error a container without an image
    container('search', {}),
    // @ts-expect-error an option no container has
    container('search', { image: 'busybox:1.37.0', replicas: 2 }),
    // @ts-expect-error a container among daemons
    daemon('sync', { command: ['sync'], after: [container('search', { image: 'busybox:1.37.0' })] }),
    // @ts-expect-error text in place of a declaration
    daemon('sync', { command: ['sync'], after: ['daemon:net'] }),
    // @ts-expect-error a daemon of no program
    daemon('sync', { command: [] }),
    // @ts-expect-error a category no server has
    instance('queue', 'jobs'),
    // @ts-expect-error a request among the parts of an environment
    environment('production', postgres()),
    // @ts-expect-error a machine beside apps
    backend('studio', host),
    // @ts-expect-error a word outside its list
    { restart: 'sometimes' } satisfies Supervision,
];
