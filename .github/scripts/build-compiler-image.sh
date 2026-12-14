#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 4 && $# != 5 ]]; then
  echo 'Usage: build-compiler-image.sh <lane> <tag> <source SHA> <recipe SHA-256> [image ID file]' >&2
  exit 1
fi

lane=$1
tag=$2
source_sha=$3
recipe_sha256=$4
image_id_file=${5:-}
if [[ ! $source_sha =~ ^[0-9a-f]{40}$ || ! $recipe_sha256 =~ ^[0-9a-f]{64}$ ]]; then
  echo 'Invalid compiler image source or recipe hash.' >&2
  exit 1
fi

case $lane in
  centos7-x86_64|alpine-x86_64)
    arch=x86_64
    docker_arch=amd64
    protoc_arch=x86_64
    ;;
  centos7-aarch64|alpine-aarch64)
    arch=aarch64
    docker_arch=arm64
    protoc_arch=aarch_64
    ;;
  *)
    echo "Unknown compiler lane: $lane" >&2
    exit 1
    ;;
esac

distro=${lane%-*}
python=python3
if [[ $distro == centos7 ]]; then
  python=python3.8
fi

# Only the recipe enters BuildKit. The image build and smoke test receive no registry credentials.
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
mkdir "$scratch/context" "$scratch/docker"
unset DOCKER_AUTH_CONFIG
export DOCKER_CONFIG="$scratch/docker"
export BUILDX_NO_DEFAULT_ATTESTATIONS=1
printf '%s\n' '{"auths":{"https://index.docker.io/v1/":{}}}' > "$DOCKER_CONFIG/config.json"

docker build --pull --platform "linux/$docker_arch" \
  --build-arg "ARCH=$arch" \
  --build-arg "PROTOC_ARCH=$protoc_arch" \
  --label "org.opencontainers.image.revision=$source_sha" \
  --label "io.statsig.server-core.compiler.lane=$lane" \
  --label "io.statsig.server-core.compiler.recipe-sha256=$recipe_sha256" \
  --iidfile "$scratch/image-id" \
  --tag "$tag" --file - "$scratch/context" < "cli/src/docker/Dockerfile.$distro"

image_id=$(<"$scratch/image-id")
[[ $image_id =~ ^sha256:[a-f0-9]{64}$ ]]
[[ $(docker image inspect "$image_id" --format '{{.Os}}/{{.Architecture}}') == "linux/$docker_arch" ]]
docker run --rm -i --pull never --network none --platform "linux/$docker_arch" \
  --entrypoint /bin/sh "$image_id" -ec '
    cargo --version
    rustc --version
    "$1" --version
    maturin --version
    node --version
    npm --version
    pnpm --version
    tsc --version
    protoc --version
  ' smoke-test "$python"

if [[ -n $image_id_file ]]; then
  printf '%s\n' "$image_id" > "$image_id_file"
fi
