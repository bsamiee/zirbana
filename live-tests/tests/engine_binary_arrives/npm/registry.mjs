// A read-only npm registry over one folder: each package's document at its name, its tarballs beside it, each tarball's address written
// from the host the request names, so the folder serves at any port.
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";

const [folder, port] = process.argv.slice(2);
const served = async (path, host) => {
  const body = await readFile(join(folder, path));
  if (path.endsWith(".tgz")) return ["application/octet-stream", body];
  const document = JSON.parse(body);
  for (const version of Object.values(document.versions)) version.dist.tarball = new URL(version.dist.tarball, `http://${host}`).href;
  return ["application/json", JSON.stringify(document)];
};
createServer(async (request, response) => {
  try {
    const [type, body] = await served(decodeURIComponent(new URL(request.url, "http://registry").pathname), request.headers.host);
    response.writeHead(200, { "content-type": type }).end(body);
  } catch {
    response.writeHead(404).end();
  }
}).listen(Number(port), "127.0.0.1", () => console.log("listening"));
