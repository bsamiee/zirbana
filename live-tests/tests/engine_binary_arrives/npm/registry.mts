import { once } from "node:events";
import { readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";

const [folder, ...projects] = process.argv.slice(2);
const server = createServer((request, response) => {
  const host = `http://${request.headers.host ?? "registry"}`;
  const served = async () => {
    const path = decodeURIComponent(new URL(request.url ?? "/", host).pathname);
    const body = await readFile(join(folder, path));
    const document = !path.endsWith(".tgz");
    response
      .writeHead(200, { "content-type": document ? "application/json" : "application/octet-stream" })
      .end(document ? JSON.stringify(JSON.parse(body.toString(), (key, value: unknown) => (key === "tarball" && typeof value === "string" ? new URL(value, host).href : value))) : body);
  };
  served().catch(() => response.writeHead(404).end());
});
server.listen(0, "127.0.0.1");
await once(server, "listening");
const address = server.address();
if (address === null || typeof address === "string") throw new Error("the registry holds no TCP port");
await Promise.all(projects.map((project) => writeFile(join(project, ".npmrc"), `@zirbana:registry=http://127.0.0.1:${address.port}/\n`)));
console.log("listening");
