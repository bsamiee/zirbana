const { mkdirSync, readFileSync, writeFileSync } = require('node:fs');
const { name } = require('./package.json');

mkdirSync('dist', { recursive: true });
writeFileSync('dist/server.js', `${readFileSync('zirbana/resources.js', 'utf8')}console.log(${JSON.stringify(name)}, proof, 'on', process.versions.node.split('.', 1)[0]);\n`);
