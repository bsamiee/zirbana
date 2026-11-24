// The kernel of the declaring package, written by hand: what every generated builder reads.

import manifest from '../package.json' with { type: 'json' };

/** Release of this package, which every document it prints states as its schema. */
export const { version } = manifest;
