import { getDb, loadResources } from './guide.js';

/** @type {Promise<{ readonly title: string }>} */
export const site = loadResources();
/** @type {string | null} */
export const authority = getDb({}).authority;
// @ts-expect-error
/** @type {string} */ export const leaked = getDb({}).password;
