const fs = require('fs');
fs.mkdirSync('dist', { recursive: true });
fs.writeFileSync('dist/server.js', fs.readFileSync('zirbana/resources.js', 'utf8') + 'console.log("lone", proof, "on", process.versions.node.split(".")[0]);\n');
