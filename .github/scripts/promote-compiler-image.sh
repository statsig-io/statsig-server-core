#!/usr/bin/env bash
set -euo pipefail

[[ $LANE =~ ^(alpine|centos7)-(aarch64|x86_64)$ ]]
[[ $APPROVED_DIGEST =~ ^sha256:[0-9a-f]{64}$ ]]
[[ $SOURCE_SHA =~ ^[0-9a-f]{40}$ && $RECIPE_SHA256 =~ ^[0-9a-f]{64}$ ]]
arch=amd64
if [[ $LANE == *-aarch64 ]]; then
  arch=arm64
fi

mode=$1
candidate_dir=$2
image="docker.io/statsig/server-core-$LANE"
compressed="$candidate_dir/compiler-$LANE.oci.tar.zst"
metadata="$candidate_dir/compiler-$LANE.json"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
config="$work/manifest"

check_manifest() {
  [[ "sha256:$(sha256sum "$config" | cut -d' ' -f1)" == "$APPROVED_DIGEST" ]]
  jq -e --arg iid "$image_id" '
    .schemaVersion == 2 and .mediaType == "application/vnd.oci.image.manifest.v1+json"
    and .config.digest == $iid and .config.mediaType == "application/vnd.oci.image.config.v1+json"
    and (.layers | type == "array" and length > 0)
    and all(.layers[]; (.urls // [] | length == 0)
      and (.mediaType == "application/vnd.oci.image.layer.v1.tar+gzip"
        or .mediaType == "application/vnd.oci.image.layer.v1.tar"))
  ' "$config" >/dev/null
}

check_config() {
  jq -e --arg arch "$arch" --arg lane "$LANE" --arg source "$SOURCE_SHA" \
    --arg recipe "$RECIPE_SHA256" '
    .os == "linux" and .architecture == $arch
    and .config.Labels["io.statsig.server-core.compiler.lane"] == $lane
    and .config.Labels["org.opencontainers.image.revision"] == $source
    and .config.Labels["io.statsig.server-core.compiler.recipe-sha256"] == $recipe
  ' >/dev/null
}

if [[ $mode == verify ]]; then
  values=$(jq -ser --arg lane "$LANE" --arg platform "linux/$arch" \
    --arg source "$SOURCE_SHA" --arg recipe "$RECIPE_SHA256" --arg digest "$APPROVED_DIGEST" '
    select(length == 1) | .[0]
    | select(.schema_version == 1 and .lane == $lane and .platform == $platform
      and .source_sha == $source and .recipe_sha256 == $recipe and .manifest_digest == $digest
      and (.image_id | test("\\Asha256:[0-9a-f]{64}\\z"))
      and (.archive_sha256 | test("\\A[0-9a-f]{64}\\z")))
    | [.image_id, .archive_sha256] | @tsv
  ' "$metadata")
  IFS=$'\t' read -r image_id archive_sha <<< "$values"
  [[ $(sha256sum "$compressed" | cut -d' ' -f1) == "$archive_sha" ]]
  zstd --decompress --stdout -- "$compressed" > "$candidate_dir/image.oci.tar"
  rm -- "$compressed"
  ref="oci-archive:$candidate_dir/image.oci.tar"
  cp -- "$candidate_dir/compiler-$LANE.manifest.json" "$config"
  check_manifest
  python3 .github/scripts/verify-compiler-oci-blobs.py "$candidate_dir/image.oci.tar" "$config"
  skopeo --override-os linux --override-arch "$arch" inspect --raw "$ref" > "$work/archive-manifest"
  cmp "$config" "$work/archive-manifest"
  skopeo --override-os linux --override-arch "$arch" inspect --config --raw "$ref" > "$work/config"
  [[ "sha256:$(sha256sum "$work/config" | cut -d' ' -f1)" == "$image_id" ]]
  check_config < "$work/config"
  cmp "$work/config" "$candidate_dir/compiler-$LANE.config.json"
  printf 'image_id=%s\n' "$image_id" >> "$GITHUB_OUTPUT"
elif [[ $mode == publish ]]; then
  image_id=$VERIFIED_IMAGE_ID
  [[ $image_id =~ ^sha256:[0-9a-f]{64}$ ]]
  auth="$work/auth.json"
  printf '{"auths":{}}\n' > "$auth"
  skopeo login --authfile "$auth" --username "${DOCKERHUB_USERNAME:?}" --password-stdin docker.io <<< "${DOCKERHUB_TOKEN:?}"
  hashed_tag="$LANE-${APPROVED_DIGEST#sha256:}"
  skopeo --override-os linux --override-arch "$arch" copy --preserve-digests \
    --dest-authfile "$auth" --digestfile "$work/copied-digest" \
    "oci-archive:$candidate_dir/image.oci.tar" "docker://$image:$hashed_tag"
  [[ $(cat "$work/copied-digest") == "$APPROVED_DIGEST" ]]
  unset DOCKERHUB_TOKEN DOCKERHUB_USERNAME
  rm -- "$auth" "$candidate_dir/image.oci.tar"
  skopeo --override-os linux --override-arch "$arch" inspect --no-creds --raw "docker://$image@$APPROVED_DIGEST" > "$config"
  check_manifest
  skopeo --override-os linux --override-arch "$arch" inspect --no-creds --config --raw "docker://$image@$APPROVED_DIGEST" > "$work/config"
  [[ "sha256:$(sha256sum "$work/config" | cut -d' ' -f1)" == "$image_id" ]]
  check_config < "$work/config"
  export DOCKER_CONFIG="$work/docker"
  unset DOCKER_AUTH_CONFIG
  mkdir "$DOCKER_CONFIG"
  printf '{"auths":{"https://index.docker.io/v1/":{}}}\n' > "$DOCKER_CONFIG/config.json"
  read_ref="$image@$APPROVED_DIGEST"
  docker pull --platform "linux/$arch" "$read_ref"
  docker image inspect "$read_ref" | jq -e --arg ref "$read_ref" --arg id "$image_id" --arg arch "$arch" '
    length == 1 and .[0].Id == $id and .[0].Os == "linux" and .[0].Architecture == $arch
    and (.[0].RepoDigests | any(.[]; ltrimstr("docker.io/") == ($ref | ltrimstr("docker.io/"))))
  ' >/dev/null
else
  exit 2
fi
