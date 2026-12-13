from base64 import b64encode
from collections.abc import Iterable, Iterator, Sequence
from contextlib import contextmanager
from hashlib import file_digest
from http import HTTPStatus
from http.client import HTTPResponse
from json import load, loads
from os import environ
from pathlib import Path
from shutil import copyfileobj
from subprocess import CalledProcessError, check_output, run
from sys import argv, stderr
from tarfile import open as open_tar
from tempfile import NamedTemporaryFile
from typing import TypedDict
from urllib.error import HTTPError
from urllib.parse import quote
from urllib.request import Request, urlopen

# --- [TYPES] ----------------------------------------------------------------------------


class Release(TypedDict):
    databaseId: int
    isDraft: bool
    isPrerelease: bool


class Asset(TypedDict):
    id: int
    name: str
    digest: str | None
    state: str


# --- [CONSTANTS] -------------------------------------------------------------------------

NPM_REGISTRY = "https://registry.npmjs.org"
NUGET_INDEX = "https://api.nuget.org/v3/index.json"

# --- [OPERATIONS] -----------------------------------------------------------------------


def digest(path: Path, algorithm: str, /) -> bytes:
    with path.open("rb") as binary:
        return file_digest(binary, algorithm).digest()


@contextmanager
def registry_response(url: str, /) -> Iterator[HTTPResponse | None]:
    try:
        response = urlopen(Request(url, headers={"Cache-Control": "no-cache"}), timeout=30)
    except HTTPError as error:
        if error.code != HTTPStatus.NOT_FOUND:
            raise
        error.close()
        yield None
    else:
        with response:
            yield response


def npm_receipt(path: Path, version: str, /) -> tuple[Path, bool]:
    with open_tar(path, "r:gz") as package:
        metadata = package.extractfile("package/package.json")
        if metadata is None:
            raise SystemExit(f"{path}: no package manifest")
        manifest = loads(metadata.read())
    name = manifest["name"]
    if manifest["version"] != version:
        raise SystemExit(f"{path}: expected {version}, found {manifest['version']}")

    with registry_response(f"{NPM_REGISTRY}/{quote(name, safe='')}/{quote(version, safe='')}") as remote:
        if remote is None:
            return path, False
        published = load(remote)["dist"]["integrity"]
    integrity = "sha512-" + b64encode(digest(path, "sha512")).decode("ascii")
    if published != integrity:
        raise SystemExit(f"{name}@{version}: the published tarball has a different digest")
    return path, True


def npm_publish(version: str, tag: str, paths: Iterable[Path], /) -> None:
    dist_tag = [] if tag == "latest" else ["--tag", tag]
    for path, published in tuple(npm_receipt(path, version) for path in paths):
        if published:
            print(f"Already published with the same digest: {path.name}", flush=True)
        else:
            run(["npm", "publish", str(path), "--registry", NPM_REGISTRY, "--provenance", "--access", "public", *dist_tag], check=True)


def nuget_missing(path: Path, version: str, /) -> bool:
    release = version.partition("+")[0].lower()
    stem = path.stem.lower()
    identity = stem.removesuffix(f".{release}")
    if not identity or identity == stem:
        raise SystemExit(f"{path.name}: expected a package at version {release}")
    with registry_response(NUGET_INDEX) as index:
        if index is None:
            raise SystemExit(f"NuGet service index is missing: {NUGET_INDEX}")
        base = next(row["@id"] for row in load(index)["resources"] if row["@type"] == "PackageBaseAddress/3.0.0")
    url = f"{base.rstrip('/')}/{identity}/{release}/{identity}.{release}.nupkg"
    with registry_response(url) as response, NamedTemporaryFile(suffix=".nupkg") as published:
        if response is None:
            return True
        copyfileobj(response, published)
        published.flush()
        try:
            verification = check_output(["dotnet", "nuget", "verify", "--all", published.name], env={**environ, "DOTNET_CLI_UI_LANGUAGE": "en"}, text=True)
        except CalledProcessError as error:
            raise SystemExit(error.output or f"NuGet signature verification failed for {path.name}") from error
    expected = b64encode(digest(path, "sha512")).decode("ascii")
    if f"Content hash: {expected}" not in map(str.strip, verification.splitlines()):
        raise SystemExit(f"{path.name}: the signed NuGet package has a different content hash")
    print(f"Already published with the same content hash: {path.name}", file=stderr)
    return False


def github_release(repo: str, tag: str, /) -> Release | None:
    owner, name = repo.split("/", 1)
    query = """
    query($owner: String!, $name: String!, $tag: String!) {
      repository(owner: $owner, name: $name) {
        release(tagName: $tag) { databaseId isDraft isPrerelease }
      }
    }
    """
    result = loads(check_output(["gh", "api", "graphql", "-f", f"query={query}", "-f", f"owner={owner}", "-f", f"name={name}", "-f", f"tag={tag}"]))
    return result["data"]["repository"]["release"]


def github_assets(endpoint: str, /) -> dict[str, Asset]:
    pages = loads(check_output(["gh", "api", "--paginate", "--slurp", f"{endpoint}/assets?per_page=100"]))
    return {asset["name"]: asset for assets in pages for asset in assets}


def github_publish(repo: str, tag: str, prerelease: str, paths: Sequence[Path], /) -> None:
    expected = {path.name: ("uploaded", f"sha256:{digest(path, 'sha256').hex()}") for path in paths}
    release = github_release(repo, tag)
    if release is None:
        run(["gh", "release", "create", tag, "--repo", repo, "--verify-tag", "--draft", "--generate-notes", f"--prerelease={prerelease}"], check=True)
        release = github_release(repo, tag)
    if release is None or release["isPrerelease"] != (prerelease == "true"):
        raise SystemExit(f"{tag}: the GitHub release is missing or has a different prerelease setting")

    endpoint = f"repos/{repo}/releases/{release['databaseId']}"
    assets = github_assets(endpoint)
    starters = {name for name, asset in assets.items() if name in expected and asset["state"] == "starter" and release["isDraft"]}
    existing = {name: (asset["state"], asset["digest"]) for name, asset in assets.items() if name not in starters}
    conflicts = sorted(name for name, receipt in existing.items() if expected.get(name) != receipt)
    if conflicts:
        raise SystemExit(f"{tag}: unexpected GitHub release assets or different digests: {', '.join(conflicts)}")
    missing = expected.keys() - existing.keys()
    if not release["isDraft"]:
        if missing:
            raise SystemExit(f"{tag}: published release is missing {', '.join(sorted(missing))}")
        return
    for name in starters:
        run(["gh", "api", "--method", "DELETE", f"repos/{repo}/releases/assets/{assets[name]['id']}"], check=True)
    pending = [str(path) for path in paths if path.name in missing]
    if pending:
        run(["gh", "release", "upload", tag, "--repo", repo, *pending], check=True)
    verified = {name: (asset["state"], asset["digest"]) for name, asset in github_assets(endpoint).items()}
    if verified != expected:
        raise SystemExit(f"{tag}: uploaded GitHub release assets do not match the attested artifacts")
    run(["gh", "release", "edit", tag, "--repo", repo, "--draft=false"], check=True)


# --- [COMPOSITION] ----------------------------------------------------------------------

if __name__ == "__main__":
    match argv[1:]:
        case ["npm", version, tag, first, *others]:
            npm_publish(version, tag, map(Path, [first, *others]))
        case ["nuget", version, package]:
            print(f"missing={str(nuget_missing(Path(package), version)).lower()}")
        case ["github", repo, tag, prerelease, first, *others]:
            github_publish(repo, tag, prerelease, tuple(map(Path, [first, *others])))
        case _:
            raise SystemExit("usage: publish.py npm VERSION DIST_TAG FILE... | nuget VERSION FILE | github REPO TAG PRERELEASE FILE...")
