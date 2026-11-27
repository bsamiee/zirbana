FROM scratch AS src
ARG SOURCE
ADD ${SOURCE} /
FROM --platform=$BUILDPLATFORM mcr.microsoft.com/dotnet/sdk:11.0.100@sha256:2794448a07118a6eaf00f29ab5d2bf44928517ce5ff86505a63a69230374f599 AS build
ARG TARGETARCH
WORKDIR /repo
COPY --from=src ["Directory.Build.props", "/repo/Directory.Build.props"]
COPY --from=src ["apps/api/Api.csproj", "/repo/apps/api/Api.csproj"]
COPY --from=src ["libs/Shared/Shared.csproj", "/repo/libs/Shared/Shared.csproj"]
RUN --mount=type=cache,target=/root/.nuget/packages dotnet restore apps/api/Api.csproj -a $TARGETARCH
COPY --from=src ["apps/api", "/repo/apps/api"]
COPY --from=src ["libs/Shared", "/repo/libs/Shared"]
RUN install -D -m 0644 /dev/stdin /repo/apps/api/zirbana/Zirbana.g.cs <<'ZIRBANA'
namespace Zirbana; public static class Proof { public const int Value = 1; }
ZIRBANA
RUN --mount=type=cache,target=/root/.nuget/packages dotnet publish apps/api/Api.csproj -a $TARGETARCH --self-contained -o /out
FROM mcr.microsoft.com/dotnet/runtime-deps:11.0.0@sha256:b392cb6e185b0c02cd8066b8b3b2e78d58f7cc15ba5d52ea3e2bfe8f3c0060f9
WORKDIR /app
COPY --from=build ["/out", "."]
