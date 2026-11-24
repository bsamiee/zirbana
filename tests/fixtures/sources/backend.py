from zirbana import app, backend, dotnet, emit, files, image, node, python, rust, setting

mode = setting("batch")
name = setting("api")
tile_size = setting("512")
site_url = setting("<url>")

emit(
    backend(
        "studio",
        apps=[
            app("ingest", python("./apps/ingest", build=["uv", "run", "compile"], cache=[".cache/compile"], env={"INGEST_MODE": mode}), settings={"mode": mode}),
            app("api", dotnet("./apps/api/Api.csproj", build=["dotnet", "publish", "-c", "Release"], cache=["obj"], env={"API_NAME": name}), settings={"name": name}),
            app("tiler", rust("./apps/tiler", bin="tiler", build=["cargo", "build", "--release", "--bin", "tiler"], cache=["target"], env={"TILE_SIZE": tile_size}), settings={"tileSize": tile_size}),
            app("docs", files("dist", node("./apps/docs", build=["pnpm", "run", "docs"], cache=[".astro"], env={"SITE_URL": site_url})), settings={"siteUrl": site_url}),
            app("legacy", image("<registry>/legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08")),
        ],
    )
)
