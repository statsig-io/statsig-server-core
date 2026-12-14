#!/usr/bin/env bash
set -euo pipefail

fail() {
  printf 'Compiler image preparation failed: %s\n' "$1" >&2
  exit 1
}

distro=${COMPILER_DISTRO:?}
arch=${COMPILER_ARCH:?}
case "$distro" in
  centos7|alpine) ;;
  *) fail 'unsupported compiler distribution' ;;
esac
case "$arch" in
  x86_64) docker_arch=amd64 ;;
  aarch64) docker_arch=arm64 ;;
  *) fail 'unsupported compiler architecture' ;;
esac

cd "${GITHUB_WORKSPACE:?}"
lane="$distro-$arch"
manifest=.github/compiler-images.json
recipe_sha256=$(sha256sum \
  cli/src/docker/Dockerfile.centos7 \
  cli/src/docker/Dockerfile.alpine \
  .github/scripts/build-compiler-image.sh | sha256sum | cut -d ' ' -f1)

# A fresh config prevents the registry client from reusing runner credentials.
docker_config=$(mktemp -d)
trap 'rm -rf -- "$docker_config"' EXIT
printf '{"auths":{"https://index.docker.io/v1/":{}}}\n' > "$docker_config/config.json"
export DOCKER_CONFIG="$docker_config"
unset DOCKER_AUTH_CONFIG

record_image() {
  local image_id=$1
  [[ "$image_id" =~ ^sha256:[0-9a-f]{64}$ ]] || fail 'invalid local compiler image ID'
  printf 'image_id=%s\n' "$image_id" >> "${GITHUB_OUTPUT:?}"
}

bootstrap_private_image() {
  if [[ ${GITHUB_REPOSITORY:-} != statsig-io/private-statsig-server-core ||
        ! -f ${GITHUB_EVENT_PATH:-} ]] ||
      ! jq -e --arg repository "$GITHUB_REPOSITORY" \
        '.repository.full_name == $repository and .repository.private == true' "$GITHUB_EVENT_PATH" >/dev/null; then
    fail "$1; promote the reviewed compiler lock before syncing or releasing"
  fi
  case "${GITHUB_EVENT_NAME:-}" in
    push|workflow_dispatch) ;;
    pull_request)
      jq -e --arg repository "$GITHUB_REPOSITORY" \
        '.pull_request.head.repo.full_name == $repository and .pull_request.head.repo.private == true' \
        "$GITHUB_EVENT_PATH" >/dev/null ||
        fail "$1; local compiler bootstrap requires a branch in private Core"
      ;;
    *) fail "$1; this event requires reviewed compiler digests" ;;
  esac
  printf '%s; building %s locally in private Core.\n' "$1" "$lane"
  local checkout_sha bootstrap_tag image_id_file
  checkout_sha=$(git rev-parse --verify HEAD)
  bootstrap_tag="statsig/server-core-$lane:bootstrap-${docker_config##*/}"
  printf 'bootstrap_tag=%s\n' "$bootstrap_tag" >> "${GITHUB_OUTPUT:?}"
  image_id_file="$docker_config/image-id"
  bash .github/scripts/build-compiler-image.sh "$lane" "$bootstrap_tag" \
    "$checkout_sha" "$recipe_sha256" "$image_id_file"
  record_image "$(<"$image_id_file")"
}

if [[ -L "$manifest" ]]; then
  fail 'compiler lock must be a regular file'
fi
if [[ ! -e "$manifest" ]]; then
  bootstrap_private_image 'reviewed compiler lock is missing'
  exit 0
fi
[[ -f "$manifest" ]] || fail 'compiler lock must be a regular file'

lock_values=$(jq -ser --arg lane "$lane" '
  def commit: type == "string" and test("\\A[0-9a-f]{40}\\z");
  def fingerprint: type == "string" and test("\\A[0-9a-f]{64}\\z");
  def valid_lane_ref:
    ("docker.io/statsig/server-core-" + .key + "@") as $prefix
    | .value | type == "string" and startswith($prefix)
      and (ltrimstr($prefix) | test("\\Asha256:[0-9a-f]{64}\\z"));

  if length == 1 then .[0] else error("expected exactly one compiler lock") end
  | if .schema_version == 1
       and (.source_sha | commit)
       and (.recipe_sha256 | fingerprint)
       and (.images | keys == ["alpine-aarch64", "alpine-x86_64", "centos7-aarch64", "centos7-x86_64"])
       and (.images | to_entries | all(.[]; valid_lane_ref))
       and (.images | [.[] | split("@")[1]] | unique | length == 4)
    then [.images[$lane], .source_sha, .recipe_sha256] | @tsv
    else error("expected a version 1 compiler lock with four distinct per-lane Docker Hub image digests")
    end
' "$manifest") || fail 'invalid compiler lock'
IFS=$'\t' read -r image source_sha locked_recipe_sha256 <<< "$lock_values"

if [[ "$recipe_sha256" != "$locked_recipe_sha256" ]]; then
  bootstrap_private_image 'reviewed compiler lock does not match current image build inputs'
  exit 0
fi

docker pull --platform "linux/$docker_arch" "$image"
image_id=$(docker image inspect "$image" | jq -er \
  --arg image "$image" \
  --arg arch "$docker_arch" \
  --arg lane "$lane" \
  --arg source "$source_sha" \
  --arg recipe "$recipe_sha256" '
    if length == 1 then .[0] else error("expected one local compiler image") end
    | select(.Os == "linux" and .Architecture == $arch)
    | select(.RepoDigests | any(.[]; ltrimstr("docker.io/") == ($image | ltrimstr("docker.io/"))))
    | select(.Config.Labels["io.statsig.server-core.compiler.lane"] == $lane)
    | select(.Config.Labels["org.opencontainers.image.revision"] == $source)
    | select(.Config.Labels["io.statsig.server-core.compiler.recipe-sha256"] == $recipe)
    | .Id | select(test("\\Asha256:[0-9a-f]{64}\\z"))
  ') || fail "pulled image metadata does not match the reviewed compiler lock for $lane"
record_image "$image_id"
