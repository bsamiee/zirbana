import { fileURLToPath } from 'node:url';

// --- [OPERATIONS] ----------------------------------------------------------------------

export const engine = (): string =>
    fileURLToPath(new URL('zirbana', import.meta.resolve(`@zirbana/cli-${process.platform}-${process.arch}/package.json`)));
