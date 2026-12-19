const fs = require('fs');
fs.mkdirSync('dist', { recursive: true });
fs.writeFileSync('dist/server.js', fs.readFileSync('zirbana/resources.js', 'utf8') + 'console.log(require("@studio/ui").word, proof);\n');
