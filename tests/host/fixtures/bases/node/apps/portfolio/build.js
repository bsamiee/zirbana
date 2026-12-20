const { mkdirSync, readFileSync, writeFileSync } = require('node:fs');

mkdirSync('dist', { recursive: true });
writeFileSync('dist/server.js', `${readFileSync('zirbana/resources.js', 'utf8')}console.log(require('@studio/ui/word').word, proof);\n`);
