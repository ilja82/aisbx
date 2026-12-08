import http.client
import io
import json
import sys
import tempfile
import unittest
import urllib.error
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import pin_images

OLD = "1" * 64
SHELL = "a" * 64
NODE = "b" * 64
FRONTEND = "c" * 64
INDEX = "application/vnd.oci.image.index.v1+json"


class Response:
    def __init__(self, body=b"", headers=None, cut=False):
        self.body = body
        self.headers = headers or {}
        self.cut = cut

    def read(self):
        if self.cut:
            raise http.client.IncompleteRead(self.body[:1], len(self.body))
        return self.body

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False


class Registry:
    def __init__(self):
        self.digests = {
            ("sbx/shell-image", "latest"): SHELL,
            ("library/node", "22-bookworm-slim"): NODE,
            ("docker/dockerfile", "1"): FRONTEND,
        }
        self.kinds = {}
        self.latest = {
            "@openai/codex": "0.200.0",
            "@earendil-works/pi-coding-agent": "1.9.0",
            "@agentclientprotocol/claude-agent-acp": "0.115.0",
        }
        self.versions = {
            "@opencode/cli": ["2.4.5", "2.10.1", "2.11.0-beta.1", "3.0.0"],
            "npm": ["9.9.4", "10.9.11", "10.10.0", "10.11.0-pre.1", "11.21.3", "12.2.3"],
        }
        self.offline = False
        self.cut_npm = False
        self.calls = []

    def __call__(self, request, timeout=None):
        url = request.full_url
        self.calls.append((request.get_method(), url))
        if self.offline:
            raise urllib.error.URLError("network is unreachable")
        if url.startswith("https://auth.docker.io/"):
            return Response(json.dumps({"token": "t"}).encode())
        if url.startswith("https://registry-1.docker.io/v2/"):
            path = url.removeprefix("https://registry-1.docker.io/v2/")
            repo, tag = path.split("/manifests/")
            if (repo, tag) not in self.digests:
                raise urllib.error.HTTPError(url, 404, "not found", {}, None)
            kind = self.kinds.get((repo, tag), INDEX)
            return Response(headers={"Content-Type": kind, "Docker-Content-Digest": "sha256:" + self.digests[(repo, tag)]})
        if url.startswith("https://registry.npmjs.org/"):
            pkg = url.removeprefix("https://registry.npmjs.org/")
            if pkg.endswith("/latest"):
                return Response(json.dumps({"version": self.latest[pkg.removesuffix("/latest")]}).encode())
            body = json.dumps({"versions": {v: {} for v in self.versions[pkg]}}).encode()
            return Response(body, cut=self.cut_npm)
        raise AssertionError(url)


def opencode(version):
    return (
        f"# syntax=docker/dockerfile:1\n"
        f"FROM docker.io/sbx/shell-image:latest\n"
        f"ENV OPENCODE_LITELLM_VERSION=2\n"
        f"# The build's version.\n"
        f"ARG OPENCODE_BUILD_VERSION={version}\n"
        f'RUN npm install -g "@opencode/cli@${{OPENCODE_BUILD_VERSION}}"\n'
    )


FILES = {
    "kits/codex-openai/codex-openai.dockerfile": (
        "# syntax=docker/dockerfile:1\n"
        "# Codex. FROM docker.io/sbx/shell-image:latest in a comment stays.\n"
        f"FROM docker.io/sbx/shell-image:latest@sha256:{OLD}\n"
        "ARG CODEX_VERSION=0.174.0\n"
        'RUN npm install -g "@openai/codex@${CODEX_VERSION}"\n'
        "ARG NPM_VERSION=10.9.11\n"
    ),
    "kits/claude-token/claude-token.dockerfile": "FROM scratch\nARG NPM_VERSION=10.9.11\n",
    "kits/opencode-litellm/opencode-litellm.dockerfile": opencode("2.4.5"),
    "kits/opencode-local/opencode-local.dockerfile": opencode("2.4.5"),
    "kits/pi-litellm/pi-litellm.dockerfile": "FROM scratch\r\nARG PI_VERSION=1.8.0\r\n",
    "kits/pi-local/pi-local.dockerfile": "FROM scratch\nARG PI_VERSION=1.8.0\n",
    "kits/claude-acp/claude-acp.dockerfile": (
        "# syntax=docker/dockerfile:1\n"
        "FROM docker.io/library/node:22-bookworm-slim AS build\n"
        "ARG ACP_VERSION=0.113.0\n"
        "FROM scratch\n"
        "COPY --from=build /out/ /\n"
        "FROM build\n"
    ),
    "kits/web/web.dockerfile": "# syntax=docker/dockerfile:1\nFROM scratch\nENV A=1\n",
    "core/src/model_fetch.rs": (
        "/// The base.\n"
        "pub const FETCHER_IMAGE: &str =\n"
        '    "docker.io/sbx/shell-image:latest";\n'
        'const OTHER: &str = "docker.io/sbx/shell-image:latest";\n'
    ),
}


class Tree:
    def __init__(self, files=FILES):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        for rel, text in files.items():
            path = self.root / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(text.encode())

    def read(self, rel):
        return (self.root / rel).read_bytes().decode()

    def snapshot(self):
        return {rel: self.read(rel) for rel in FILES}

    def close(self):
        self.tmp.cleanup()


class PinImagesTest(unittest.TestCase):
    def setUp(self):
        self.tree = Tree()
        self.registry = Registry()
        patcher = mock.patch.object(pin_images.urllib.request, "urlopen", self.registry)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.addCleanup(self.tree.close)

    def run_script(self, check=False):
        out, err = io.StringIO(), io.StringIO()
        code = pin_images.run(self.tree.root, check, out, err)
        return code, out.getvalue(), err.getvalue()

    def test_pins_digests_and_versions_and_nothing_else(self):
        code, out, _ = self.run_script()
        self.assertEqual(code, 0)
        expected = dict(FILES)
        expected["kits/codex-openai/codex-openai.dockerfile"] = (
            f"# syntax=docker/dockerfile:1@sha256:{FRONTEND}\n"
            "# Codex. FROM docker.io/sbx/shell-image:latest in a comment stays.\n"
            f"FROM docker.io/sbx/shell-image:latest@sha256:{SHELL}\n"
            "ARG CODEX_VERSION=0.200.0\n"
            'RUN npm install -g "@openai/codex@${CODEX_VERSION}"\n'
            "ARG NPM_VERSION=10.10.0\n"
        )
        expected["kits/claude-token/claude-token.dockerfile"] = "FROM scratch\nARG NPM_VERSION=10.10.0\n"
        for kit in ("opencode-litellm", "opencode-local"):
            expected[f"kits/{kit}/{kit}.dockerfile"] = (
                opencode("2.10.1")
                .replace("dockerfile:1\n", f"dockerfile:1@sha256:{FRONTEND}\n")
                .replace("latest\n", f"latest@sha256:{SHELL}\n")
            )
        expected["kits/pi-litellm/pi-litellm.dockerfile"] = "FROM scratch\r\nARG PI_VERSION=1.9.0\r\n"
        expected["kits/pi-local/pi-local.dockerfile"] = "FROM scratch\nARG PI_VERSION=1.9.0\n"
        expected["kits/claude-acp/claude-acp.dockerfile"] = (
            f"# syntax=docker/dockerfile:1@sha256:{FRONTEND}\n"
            f"FROM docker.io/library/node:22-bookworm-slim@sha256:{NODE} AS build\n"
            "ARG ACP_VERSION=0.113.0\n"
            "FROM scratch\n"
            "COPY --from=build /out/ /\n"
            "FROM build\n"
        )
        expected["kits/web/web.dockerfile"] = f"# syntax=docker/dockerfile:1@sha256:{FRONTEND}\nFROM scratch\nENV A=1\n"
        expected["core/src/model_fetch.rs"] = (
            "/// The base.\n"
            "pub const FETCHER_IMAGE: &str =\n"
            f'    "docker.io/sbx/shell-image:latest@sha256:{SHELL}";\n'
            'const OTHER: &str = "docker.io/sbx/shell-image:latest";\n'
        )
        self.assertEqual(self.tree.snapshot(), expected)
        self.assertIn(
            f"kits/codex-openai/codex-openai.dockerfile:3: docker.io/sbx/shell-image:latest@sha256:{OLD}"
            f" -> docker.io/sbx/shell-image:latest@sha256:{SHELL}\n",
            out,
        )
        self.assertIn("kits/codex-openai/codex-openai.dockerfile:4: @openai/codex 0.174.0 -> 0.200.0\n", out)
        self.assertIn("kits/claude-token/claude-token.dockerfile:2: npm 10.9.11 -> 10.10.0\n", out)
        self.assertIn("core/src/model_fetch.rs:3: docker.io/sbx/shell-image:latest -> ", out)

    def test_a_second_run_changes_nothing(self):
        self.run_script()
        before = self.tree.snapshot()
        code, out, _ = self.run_script()
        self.assertEqual((code, out), (0, ""))
        self.assertEqual(self.tree.snapshot(), before)
        self.assertEqual(self.run_script(check=True)[0], 0)

    def test_check_reports_drift_and_writes_nothing(self):
        code, out, _ = self.run_script(check=True)
        self.assertEqual(code, 1)
        self.assertIn("@openai/codex 0.174.0 -> 0.200.0", out)
        self.assertEqual(self.tree.snapshot(), FILES)

    def test_the_held_acp_version_is_reported_not_changed(self):
        code, _, err = self.run_script()
        self.assertEqual(code, 0)
        self.assertIn("claude-agent-acp held at 0.113.0 (latest 0.115.0)", err)
        self.assertIn("ARG ACP_VERSION=0.113.0\n", self.tree.read("kits/claude-acp/claude-acp.dockerfile"))

    def test_an_unknown_tag_fails_and_keeps_that_item(self):
        del self.registry.digests[("library/node", "22-bookworm-slim")]
        code, _, err = self.run_script()
        self.assertNotEqual(code, 0)
        self.assertIn("unresolved: kits/claude-acp/claude-acp.dockerfile:2: docker.io/library/node:22-bookworm-slim: HTTP 404", err)
        acp = self.tree.read("kits/claude-acp/claude-acp.dockerfile")
        self.assertIn("FROM docker.io/library/node:22-bookworm-slim AS build\n", acp)
        self.assertIn(f"dockerfile:1@sha256:{FRONTEND}\n", acp)
        self.assertIn("ARG CODEX_VERSION=0.200.0\n", self.tree.read("kits/codex-openai/codex-openai.dockerfile"))

    def test_a_single_platform_image_is_not_pinned(self):
        self.registry.kinds[("sbx/shell-image", "latest")] = "application/vnd.oci.image.manifest.v1+json"
        code, _, err = self.run_script()
        self.assertNotEqual(code, 0)
        self.assertIn("is not a multi-platform index", err)
        self.assertIn(f"@sha256:{OLD}\n", self.tree.read("kits/codex-openai/codex-openai.dockerfile"))

    def test_no_network_fails_and_changes_nothing(self):
        self.registry.offline = True
        code, out, err = self.run_script()
        self.assertNotEqual(code, 0)
        self.assertEqual(out, "")
        self.assertIn("network is unreachable", err)
        self.assertIn("unresolved: kits/pi-local/pi-local.dockerfile:2: @earendil-works/pi-coding-agent", err)
        self.assertEqual(self.tree.snapshot(), FILES)

    def test_a_cut_connection_fails_and_keeps_that_item(self):
        self.registry.cut_npm = True
        code, _, err = self.run_script()
        self.assertEqual(code, 2)
        self.assertIn("unresolved: kits/opencode-litellm/opencode-litellm.dockerfile:5: @opencode/cli", err)
        self.assertIn("IncompleteRead", err)
        self.assertIn("ARG OPENCODE_BUILD_VERSION=2.4.5\n", self.tree.read("kits/opencode-litellm/opencode-litellm.dockerfile"))
        self.assertIn("ARG CODEX_VERSION=0.200.0\n", self.tree.read("kits/codex-openai/codex-openai.dockerfile"))

    def test_each_item_is_asked_once(self):
        self.run_script()
        heads = [url for method, url in self.registry.calls if method == "HEAD"]
        self.assertEqual(len(heads), len(set(heads)))
        self.assertEqual(len(heads), 3)

    def test_npm_itself_stays_in_the_major_its_line_names(self):
        (self.tree.root / "kits/claude-token/claude-token.dockerfile").write_text("FROM scratch\nARG NPM_VERSION=11.0.0\n")
        fetch = self.tree.root / "core/src/model_fetch.rs"
        fetch.write_text(fetch.read_text() + "ARG NPM_VERSION=10.9.11\n")
        code, out, _ = self.run_script()
        self.assertEqual(code, 0)
        self.assertEqual(self.tree.read("kits/claude-token/claude-token.dockerfile"), "FROM scratch\nARG NPM_VERSION=11.21.3\n")
        self.assertIn("ARG NPM_VERSION=10.10.0\n", self.tree.read("kits/codex-openai/codex-openai.dockerfile"))
        self.assertTrue(self.tree.read("core/src/model_fetch.rs").endswith("ARG NPM_VERSION=10.9.11\n"))
        self.assertNotIn("12.2.3", out)

    def test_an_unknown_npm_major_fails_and_keeps_the_line(self):
        (self.tree.root / "kits/claude-token/claude-token.dockerfile").write_text("FROM scratch\nARG NPM_VERSION=13.0.0\n")
        code, _, err = self.run_script()
        self.assertNotEqual(code, 0)
        self.assertIn("unresolved: kits/claude-token/claude-token.dockerfile:2: npm: npm: no release in major 13", err)
        self.assertEqual(self.tree.read("kits/claude-token/claude-token.dockerfile"), "FROM scratch\nARG NPM_VERSION=13.0.0\n")

    def test_a_missing_npm_pin_line_fails(self):
        (self.tree.root / "kits/pi-local/pi-local.dockerfile").write_text("FROM scratch\n")
        code, _, err = self.run_script()
        self.assertNotEqual(code, 0)
        self.assertIn("kits/pi-local/pi-local.dockerfile: @earendil-works/pi-coding-agent: no line ARG PI_VERSION=x.y.z", err)


class RepositoryTest(unittest.TestCase):
    def test_docker_hub_names(self):
        self.assertEqual(pin_images.repository("docker.io/sbx/shell-image"), "sbx/shell-image")
        self.assertEqual(pin_images.repository("docker/sandbox-templates"), "docker/sandbox-templates")
        self.assertEqual(pin_images.repository("docker.io/library/node"), "library/node")
        self.assertEqual(pin_images.repository("node"), "library/node")

    def test_other_registries_are_refused(self):
        with self.assertRaises(pin_images.Unresolved):
            pin_images.repository("ghcr.io/owner/image")


if __name__ == "__main__":
    unittest.main()
