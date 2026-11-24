// A read-only npm registry over one folder: each package's document at its name, its tarballs beside it, each tarball's address written
// from the host the request names. It listens on a port the system picks, and names that port in the `.npmrc` of each project folder.
import { readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";

const [folder, ...projects] = process.argv.slice(2);
const served = async (path, host) => {
  const body = await readFile(join(folder, path));
  if (path.endsWith(".tgz")) return ["application/octet-stream", body];
  const document = JSON.parse(body);
  for (const version of Object.values(document.versions)) version.dist.tarball = new URL(version.dist.tarball, `http://${host}`).href;
  return ["application/json", JSON.stringify(document)];
};
const server = createServer(async (request, response) => {
  try {
    const [type, body] = await served(decodeURIComponent(new URL(request.url, "http://registry").pathname), request.headers.host);
    response.writeHead(200, { "content-type": type }).end(body);
  } catch {
    response.writeHead(404).end();
  }
}).listen(0, "127.0.0.1", async () => {
  const npmrc = `@zirbana:registry=http://127.0.0.1:${server.address().port}/\n`;
  await Promise.all(projects.map((project) => writeFile(join(project, ".npmrc"), npmrc)));
  console.log("listening");
});
