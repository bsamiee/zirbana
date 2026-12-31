import type { DescService } from "@bufbuild/protobuf";
import { createClient } from "@connectrpc/connect";
import type { Client } from "@connectrpc/connect";
import { createGrpcTransport } from "@connectrpc/connect-node";
import type { GrpcTransportOptions } from "@connectrpc/connect-node";

/** Client of a gRPC service by its generated description. `options` are those of the transport of Connect. */
export const createStub: <Service extends DescService>(service: Service, connection: Pick<Process, "authority" | "url">, options?: Omit<GrpcTransportOptions, "baseUrl">) => Client<Service> =
    (service, { authority, url }, options) => {
        const trust = authority !== null && url.startsWith("https:") ? { ca: readFileSync(authority) } : {};
        const nodeOptions = { ...trust, ...options?.nodeOptions };
        return createClient(service, createGrpcTransport({ ...options, baseUrl: url, nodeOptions }));
    };
