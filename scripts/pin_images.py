"""Pin the base images and npm packages of the shipped kit images to the registries' current values.

    python3 scripts/pin_images.py           rewrite every pin that moved, print each change
    python3 scripts/pin_images.py --check   write nothing, exit 1 when a pin moved

Pins: every `FROM` and `# syntax=` image in kits/*/*.dockerfile and the model-list kit's base image in
core/src/model_fetch.rs (`<image>:<tag>@sha256:<index digest>`), the npm versions in NPM_PINS, and every
`ARG NPM_VERSION=x.y.z` of a kit Dockerfile (npm itself, within the major it names).
"""

import argparse
import http.client
import json
import re
import sys
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TIMEOUT = 30

INDEX_TYPES = (
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
)
AUTH = "https://auth.docker.io/token?service=registry.docker.io&scope=repository:{repo}:pull"
MANIFEST = "https://registry-1.docker.io/v2/{repo}/manifests/{tag}"
NPM = "https://registry.npmjs.org/{pkg}"

REF = r"(?P<image>[a-z0-9][a-z0-9._/-]*):(?P<tag>[A-Za-z0-9_][A-Za-z0-9_.-]*)(?:@sha256:(?P<digest>[0-9a-f]{64}))?"
DOCKERFILE_IMAGE = re.compile(r"^(?:FROM[ \t]+(?:--platform=\S+[ \t]+)?|# syntax=)" + REF + r"(?=\s|$)", re.M)
MODEL_FETCH = "core/src/model_fetch.rs"
MODEL_FETCH_IMAGE = re.compile(r"^pub const FETCHER_IMAGE: &str =\s*\"" + REF + r"\";$", re.M)

VERSION = r"(?P<version>\d+\.\d+\.\d+)"
NPM_PINS = (
    ("kits/codex-openai/codex-openai.dockerfile", "ARG CODEX_VERSION=", "@openai/codex", None),
    ("kits/opencode-litellm/opencode-litellm.dockerfile", "ARG OPENCODE_BUILD_VERSION=", "@opencode/cli", "OPENCODE_LITELLM_VERSION"),
    ("kits/opencode-local/opencode-local.dockerfile", "ARG OPENCODE_BUILD_VERSION=", "@opencode/cli", "OPENCODE_LITELLM_VERSION"),
    ("kits/pi-litellm/pi-litellm.dockerfile", "ARG PI_VERSION=", "@earendil-works/pi-coding-agent", None),
    ("kits/pi-local/pi-local.dockerfile", "ARG PI_VERSION=", "@earendil-works/pi-coding-agent", None),
)
NPM_SELF = re.compile(r"^ARG NPM_VERSION=" + VERSION + r"\r?$", re.M)
HELD_PINS = (
    ("kits/claude-acp/claude-acp.dockerfile", "ARG ACP_VERSION=", "@agentclientprotocol/claude-agent-acp"),
)


class Unresolved(Exception):
    pass


def fetch(url, headers=None, method="GET"):
    request = urllib.request.Request(url, headers=headers or {}, method=method)
    try:
        with urllib.request.urlopen(request, timeout=TIMEOUT) as response:
            return response.headers, response.read()
    except urllib.error.HTTPError as e:
        raise Unresolved(f"HTTP {e.code} from {url}") from None
    except (urllib.error.URLError, http.client.HTTPException, OSError) as e:
        raise Unresolved(f"{url}: {getattr(e, 'reason', e)}") from None


def repository(image):
    parts = image.split("/")
    if parts[0] in ("docker.io", "index.docker.io"):
        parts = parts[1:]
    elif "." in parts[0] or ":" in parts[0] or parts[0] == "localhost":
        raise Unresolved(f"{image}: only Docker Hub images are supported")
    if len(parts) == 1:
        parts = ["library", *parts]
    return "/".join(parts)


def resolve_digest(image, tag):
    repo = repository(image)
    _, body = fetch(AUTH.format(repo=repo))
    try:
        token = json.loads(body)["token"]
    except (ValueError, KeyError, TypeError):
        raise Unresolved(f"{image}: no token from auth.docker.io") from None
    headers, _ = fetch(
        MANIFEST.format(repo=repo, tag=tag),
        {"Authorization": f"Bearer {token}", "Accept": ", ".join(INDEX_TYPES)},
        method="HEAD",
    )
    kind = (headers.get("Content-Type") or "").split(";")[0].strip()
    if kind not in INDEX_TYPES:
        raise Unresolved(f"{image}:{tag} is not a multi-platform index ({kind or 'no content type'})")
    digest = headers.get("Docker-Content-Digest") or ""
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise Unresolved(f"{image}:{tag}: no sha256 digest in the registry's answer")
    return digest.removeprefix("sha256:")


def parse_version(text):
    m = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)", text)
    return tuple(int(n) for n in m.groups()) if m else None


def npm_latest(pkg, major=None):
    url = NPM.format(pkg=urllib.parse.quote(pkg, safe="@/"))
    if major is None:
        _, body = fetch(url + "/latest")
        try:
            version = json.loads(body)["version"]
        except (ValueError, KeyError, TypeError):
            raise Unresolved(f"{pkg}: no version in the npm registry's answer") from None
        if parse_version(version) is None:
            raise Unresolved(f"{pkg}: latest is {version}, not x.y.z")
        return version
    _, body = fetch(url, {"Accept": "application/vnd.npm.install-v1+json"})
    try:
        versions = json.loads(body)["versions"]
    except (ValueError, KeyError, TypeError):
        raise Unresolved(f"{pkg}: no versions in the npm registry's answer") from None
    matching = [v for v in map(parse_version, versions) if v and v[0] == major]
    if not matching:
        raise Unresolved(f"{pkg}: no release in major {major}")
    return ".".join(map(str, max(matching)))


class Resolver:
    def __init__(self):
        self.cache = {}

    def get(self, key, compute):
        if key not in self.cache:
            try:
                self.cache[key] = compute()
            except Unresolved as e:
                self.cache[key] = e
        value = self.cache[key]
        if isinstance(value, Unresolved):
            raise value
        return value


def image_sites(root):
    for path in sorted((root / "kits").glob("*/*.dockerfile")):
        yield path, DOCKERFILE_IMAGE
    yield root / MODEL_FETCH, MODEL_FETCH_IMAGE


def range_major(text, env):
    m = re.search(rf"^ENV {env}=(\d+)\r?$", text, re.M)
    if m:
        return int(m.group(1))
    raise Unresolved(f"no ENV {env}=<major> to take the range from")


def line_of(text, offset):
    return text.count("\n", 0, offset) + 1


def plan_file(root, path, resolver, errors):
    rel = path.relative_to(root).as_posix()
    text = path.read_bytes().decode("utf-8")
    edits = []
    changes = []

    for pattern in [p for site, p in image_sites(root) if site == path]:
        for m in pattern.finditer(text):
            image, tag, old = m.group("image", "tag", "digest")
            n = line_of(text, m.start("image"))
            try:
                new = resolver.get(("image", image, tag), lambda: resolve_digest(image, tag))
            except Unresolved as e:
                errors.append(f"{rel}:{n}: {image}:{tag}: {e}")
                continue
            if new != old:
                was = f"{image}:{tag}@sha256:{old}" if old else f"{image}:{tag}"
                changes.append(f"{rel}:{n}: {was} -> {image}:{tag}@sha256:{new}")
                end = m.end("digest") if old else m.end("tag")
                edits.append((m.end("tag"), end, f"@sha256:{new}"))

    for site, prefix, pkg, env in NPM_PINS:
        if root / site != path:
            continue
        matches = list(re.finditer("^" + re.escape(prefix) + VERSION + r"\r?$", text, re.M))
        if not matches:
            errors.append(f"{rel}: {pkg}: no line {prefix}x.y.z")
        for m in matches:
            n = line_of(text, m.start())
            try:
                major = range_major(text, env) if env else None
                new = resolver.get(("npm", pkg, major), lambda: npm_latest(pkg, major))
            except Unresolved as e:
                errors.append(f"{rel}:{n}: {pkg}: {e}")
                continue
            if new != m.group("version"):
                changes.append(f"{rel}:{n}: {pkg} {m.group('version')} -> {new}")
                edits.append((*m.span("version"), new))

    if path.parent.parent == root / "kits":
        for m in NPM_SELF.finditer(text):
            n = line_of(text, m.start())
            major = parse_version(m.group("version"))[0]
            try:
                new = resolver.get(("npm", "npm", major), lambda: npm_latest("npm", major))
            except Unresolved as e:
                errors.append(f"{rel}:{n}: npm: {e}")
                continue
            if new != m.group("version"):
                changes.append(f"{rel}:{n}: npm {m.group('version')} -> {new}")
                edits.append((*m.span("version"), new))

    for start, end, new in sorted(edits, reverse=True):
        text = text[:start] + new + text[end:]
    return text, changes


def held(root, resolver):
    out = []
    for site, prefix, pkg in HELD_PINS:
        text = (root / site).read_bytes().decode("utf-8")
        m = re.search("^" + re.escape(prefix) + VERSION + r"\r?$", text, re.M)
        if not m:
            out.append(f"{site}: {pkg}: no line {prefix}x.y.z")
            continue
        try:
            latest = resolver.get(("npm", pkg, None), lambda: npm_latest(pkg))
        except Unresolved as e:
            latest = f"unknown ({e})"
        if latest != m.group("version"):
            out.append(f"{site}: {pkg} held at {m.group('version')} (latest {latest}); change it by hand")
    return out


def run(root, check, out=sys.stdout, err=sys.stderr):
    resolver = Resolver()
    errors = []
    drift = False
    paths = sorted({p for p, _ in image_sites(root)} | {root / site for site, *_ in NPM_PINS})
    for path in paths:
        text, changes = plan_file(root, path, resolver, errors)
        for change in changes:
            print(change, file=out)
        if changes:
            drift = True
            if not check:
                path.write_bytes(text.encode("utf-8"))
    for line in held(root, resolver):
        print(line, file=err)
    for error in errors:
        print(f"unresolved: {error}", file=err)
    if errors:
        return 2
    return 1 if check and drift else 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true", help="write nothing; exit 1 when a pin moved")
    parser.add_argument("--root", type=Path, default=ROOT, help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    return run(args.root.resolve(), args.check)


if __name__ == "__main__":
    sys.exit(main())
