import type { DescService } from "@bufbuild/protobuf";
import { createClient } from "@connectrpc/connect";
import type { Client } from "@connectrpc/connect";
import { createGrpcTransport } from "@connectrpc/connect-node";
import type { GrpcTransportOptions } from "@connectrpc/connect-node";

export type { Client } from "@connectrpc/connect";

/** Options of the gRPC transport of Connect, beside the address. */
export type TransportOptions = Omit<GrpcTransportOptions, "baseUrl">;

/** Client of a gRPC service by its generated description. `options` are those of the transport of Connect. */
export const createStub: <Service extends DescService>(service: Service, connection: Address, options?: TransportOptions) => Client<Service> =
    (service, connection, options) =>
        createClient(service, createGrpcTransport({ ...options, baseUrl: connection.url, nodeOptions: { ca: readAuthority(connection), ...options?.nodeOptions } }));
