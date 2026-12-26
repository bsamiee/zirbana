import manifest from '../package.json' with { type: 'json' };
import proof from './resources.js';

console.log(manifest.name, proof, 'on', process.versions.node.split('.', 1)[0]);
