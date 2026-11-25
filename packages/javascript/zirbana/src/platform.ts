// The engine binary of this computer's platform package, one of the declaring package's optional dependencies that npm and pnpm install by its
// `os` and `cpu`, with no install script: the path the `zirbana` command and `zirbana/test` start.

import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';

/** The platform package's name for this computer. */
export const platform = `@zirbana/cli-${process.platform}-${process.arch}`;

/** The engine of the platform package, or none where it is not installed. */
export const engine = (): string | undefined => {
    try {
        return join(dirname(createRequire(import.meta.url).resolve(`${platform}/package.json`)), 'zirbana');
    } catch {
        return undefined;
    }
};
