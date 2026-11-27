import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';

export const platform = `@zirbana/cli-${process.platform}-${process.arch}`;

export const engine = (): string | undefined => {
    try {
        return join(dirname(createRequire(import.meta.url).resolve(`${platform}/package.json`)), 'zirbana');
    } catch {
        return undefined;
    }
};
