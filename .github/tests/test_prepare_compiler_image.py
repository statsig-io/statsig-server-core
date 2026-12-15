import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
PREPARE = ROOT / ".github/actions/build-server-core-docker-image/prepare.sh"
PRIVATE_REPO = "statsig-io/private-statsig-server-core"
PUBLIC_REPO = "statsig-io/statsig-server-core"
IMAGE = "docker.io/statsig/server-core-"
SOURCE = "a" * 40
IMAGE_ID = "sha256:" + "f" * 64
LANES = {
    "centos7-x86_64": "amd64",
    "centos7-aarch64": "arm64",
    "alpine-x86_64": "amd64",
    "alpine-aarch64": "arm64",
}
RECIPE = (
    "cli/src/docker/Dockerfile.centos7",
    "cli/src/docker/Dockerfile.alpine",
    ".github/scripts/build-compiler-image.sh",
)


class PrepareCompilerImageTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.workspace = Path(directory.name)
        self.log = self.workspace / "docker.log"
        self.output = self.workspace / "github-output"
        self.event = self.workspace / "event.json"
        self.manifest = self.workspace / ".github/compiler-images.json"

        for path in RECIPE:
            file = self.workspace / path
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text(f"# {path}\n")
        (self.workspace / RECIPE[-1]).write_text(
            'printf "bootstrap %s %s %s %s\\n" "$1" "$2" "$3" "$4" >> "$DOCKER_LOG"\n'
            'printf "%s\\n" "$DOCKER_BOOTSTRAP_ID" > "$5"\n'
        )
        input_digests = "".join(
            f"{hashlib.sha256((self.workspace / path).read_bytes()).hexdigest()}  {path}\n"
            for path in RECIPE
        )
        self.lock = {
            "schema_version": 1,
            "source_sha": SOURCE,
            "recipe_sha256": hashlib.sha256(input_digests.encode()).hexdigest(),
            "images": {
                lane: f"{IMAGE}{lane}@sha256:{str(index) * 64}"
                for index, lane in enumerate(LANES, 1)
            },
        }
        self.write_lock()

        self.stub("git", f"printf '%s\\n' '{SOURCE}'")
        self.stub(
            "docker",
            r'''
set -e
test "$DOCKER_CONFIG" != "ambient-config"
test -z "${DOCKER_AUTH_CONFIG+x}"
test "$(cat "$DOCKER_CONFIG/config.json")" = '{"auths":{"https://index.docker.io/v1/":{}}}'
printf '%s\n' "$*" >> "$DOCKER_LOG"
case "$1 $2" in
  "pull --platform") test "$DOCKER_PULL_OK" = true ;;
  "image inspect") printf '%s\n' "$DOCKER_INSPECT" ;;
  *) exit 1 ;;
esac
''',
        )

    def stub(self, name, body):
        path = self.workspace / name
        path.write_text("#!/usr/bin/env bash\n" + body)
        path.chmod(0o755)

    def write_lock(self):
        self.manifest.write_text(json.dumps(self.lock))

    def prepare(
        self, lane="centos7-x86_64", *, repository=PUBLIC_REPO, private=False,
        event="push", pr_head=None, pull_ok=True, inspect_override=None, bootstrap_id=IMAGE_ID,
    ):
        self.log.unlink(missing_ok=True)
        self.output.unlink(missing_ok=True)
        payload = {"repository": {"full_name": repository, "private": private}}
        if pr_head is not None:
            payload["pull_request"] = {"head": {"repo": pr_head}}
        self.event.write_text(json.dumps(payload))

        distro, arch = lane.split("-", 1)
        image = self.lock["images"].get(lane)
        inspect = {
            "Id": IMAGE_ID,
            "Os": "linux",
            "Architecture": LANES.get(lane),
            "RepoDigests": [image],
            "Config": {
                "Labels": {
                    "io.statsig.server-core.compiler.lane": lane,
                    "org.opencontainers.image.revision": SOURCE,
                    "io.statsig.server-core.compiler.recipe-sha256": self.lock["recipe_sha256"],
                },
            },
        }
        if inspect_override:
            inspect.update(inspect_override)
        return subprocess.run(
            ["bash", PREPARE],
            env={
                **os.environ,
                "PATH": f'{self.workspace}:{os.environ["PATH"]}',
                "GITHUB_WORKSPACE": str(self.workspace),
                "GITHUB_REPOSITORY": repository,
                "GITHUB_EVENT_NAME": event,
                "GITHUB_EVENT_PATH": str(self.event),
                "GITHUB_OUTPUT": str(self.output),
                "COMPILER_DISTRO": distro,
                "COMPILER_ARCH": arch,
                "DOCKER_CONFIG": "ambient-config",
                "DOCKER_AUTH_CONFIG": "ambient-auth",
                "DOCKER_LOG": str(self.log),
                "DOCKER_PULL_OK": str(pull_ok).lower(),
                "DOCKER_INSPECT": json.dumps([inspect]),
                "DOCKER_BOOTSTRAP_ID": bootstrap_id,
            },
            capture_output=True,
            text=True,
        )

    def test_public_uses_only_anonymous_pull_and_inspect_in_each_lane(self):
        for lane, platform in LANES.items():
            with self.subTest(lane=lane):
                result = self.prepare(lane)
                self.assertEqual(result.returncode, 0, result.stderr)
                image = self.lock["images"][lane]
                self.assertEqual(self.log.read_text().splitlines(), [
                    f"pull --platform linux/{platform} {image}",
                    f"image inspect {image}",
                ])
                self.assertEqual(self.output.read_text(), f"image_id={IMAGE_ID}\n")

    def test_public_and_other_repositories_fail_closed_without_lock(self):
        self.manifest.unlink()
        for repository, private in [
            (PUBLIC_REPO, False),
            (PRIVATE_REPO, False),
            ("other/private-fork", True),
        ]:
            with self.subTest(repository=repository):
                result = self.prepare(repository=repository, private=private)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(self.log.exists())

    def test_only_private_core_nonrelease_events_can_bootstrap(self):
        self.manifest.unlink()
        same_repo = {"full_name": PRIVATE_REPO, "private": True}
        fork = {"full_name": "other/private-fork", "private": True}
        bootstrap_tags = set()
        for event, pr_head, allowed in [
            ("push", None, True),
            ("workflow_dispatch", None, True),
            ("pull_request", same_repo, True),
            ("pull_request", fork, False),
            ("pull_request", None, False),
            ("pull_request_target", same_repo, False),
            ("release", None, False),
        ]:
            with self.subTest(event=event, pr_head=pr_head):
                result = self.prepare(
                    repository=PRIVATE_REPO, private=True, event=event, pr_head=pr_head,
                )
                if allowed:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    action, lane, unique_tag, source, recipe = self.log.read_text().split()
                    self.assertEqual((action, lane), ("bootstrap", "centos7-x86_64"))
                    self.assertTrue(unique_tag.startswith("statsig/server-core-centos7-x86_64:bootstrap-"))
                    self.assertNotIn(unique_tag, bootstrap_tags)
                    bootstrap_tags.add(unique_tag)
                    self.assertEqual((source, recipe), (SOURCE, self.lock["recipe_sha256"]))
                    self.assertEqual(
                        self.output.read_text(), f"bootstrap_tag={unique_tag}\nimage_id={IMAGE_ID}\n",
                    )
                else:
                    self.assertNotEqual(result.returncode, 0)
                    self.assertFalse(self.log.exists())

    def test_changed_recipe_fails_public_and_bootstraps_private(self):
        (self.workspace / RECIPE[0]).write_text("changed recipe\n")
        result = self.prepare()
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.log.exists())

        result = self.prepare(repository=PRIVATE_REPO, private=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.log.read_text().startswith("bootstrap centos7-x86_64 "))

    def test_invalid_lock_never_bootstraps_private(self):
        lane = "alpine-aarch64"
        original = self.lock["images"][lane]
        for invalid_ref in [
            f"{IMAGE}{lane}:latest", original.replace("docker.io/", "ghcr.io/"),
            original.replace("alpine-aarch64", "centos7-aarch64"), "docker.io/statsig/server-core@sha256:" + "a" * 64,
            original + "\n", self.lock["images"]["alpine-x86_64"],
        ]:
            with self.subTest(invalid_ref=invalid_ref):
                self.lock["images"][lane] = invalid_ref
                self.write_lock()
                result = self.prepare(repository=PRIVATE_REPO, private=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(self.log.exists())

    def test_wrong_lane_platform_or_digest_is_never_exported(self):
        for override in [
            {"Architecture": "arm64"}, {"RepoDigests": ["incorrect digest"]},
            {"Config": {"Labels": {"io.statsig.server-core.compiler.lane": "alpine-x86_64"}}},
        ]:
            with self.subTest(override=override):
                result = self.prepare(inspect_override=override)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(self.output.exists())

    def test_docker_hub_short_repo_digest_is_accepted(self):
        ref = self.lock["images"]["centos7-x86_64"]
        result = self.prepare(inspect_override={"RepoDigests": [ref.removeprefix("docker.io/")]})
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_failed_pull_never_falls_back(self):
        result = self.prepare(repository=PRIVATE_REPO, private=True, pull_ok=False)
        self.assertNotEqual(result.returncode, 0)
        image = self.lock["images"]["centos7-x86_64"]
        self.assertEqual(self.log.read_text().splitlines(), [f"pull --platform linux/amd64 {image}"])
        self.assertFalse(self.output.exists())

    def test_invalid_bootstrap_image_id_is_never_exported(self):
        self.manifest.unlink()
        result = self.prepare(repository=PRIVATE_REPO, private=True, bootstrap_id="latest")
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("image_id=", self.output.read_text())


if __name__ == "__main__":
    unittest.main()
