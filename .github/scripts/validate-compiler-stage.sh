#!/usr/bin/env bash
set -euo pipefail

[[ $GITHUB_REPOSITORY == statsig-io/private-statsig-server-core ]]
[[ $STAGE_RUN_ID =~ ^[1-9][0-9]{0,18}$ ]]
[[ $GITHUB_SHA =~ ^[0-9a-f]{40}$ ]]
api="repos/$GITHUB_REPOSITORY"
workflow_id=$(gh api "$api/actions/workflows/compiler-images.yml" --jq .id)
run=$(gh api "$api/actions/runs/$STAGE_RUN_ID")
source=$(jq -er --arg repo "$GITHUB_REPOSITORY" --arg workflow "$workflow_id" '
  select((.workflow_id | tostring) == $workflow
    and .status == "completed" and .conclusion == "success"
    and .repository.full_name == $repo and .repository.private == true
    and .head_repository.full_name == $repo and .head_repository.private == true
    and .head_branch == "main" and .event == "workflow_dispatch")
  | .head_sha | select(test("\\A[0-9a-f]{40}\\z"))
' <<< "$run")

source_tree=$(gh api "$api/git/commits/$source" --jq .tree.sha)
[[ $source_tree =~ ^[0-9a-f]{40}$ ]]
fetch_args=(--filter=blob:none --no-tags)
if [[ $(git rev-parse --is-shallow-repository) == true ]]; then
  fetch_args+=(--unshallow)
fi
git -c credential.helper= -c 'credential.helper=!gh auth git-credential' \
  fetch "${fetch_args[@]}" origin refs/heads/main
main=$(git rev-parse --verify FETCH_HEAD)
if ! git log --first-parent --format=%T "$main" | grep -Fx "$source_tree" >/dev/null; then
  echo 'The stage tree must exactly match a first-parent tree on protected private main.' >&2
  exit 1
fi

verify_current_file() {
  local path=$1 trusted_entry mode type blob
  trusted_entry=$(git ls-tree "$main" -- "$path")
  read -r mode type blob _ <<< "$trusted_entry"
  if [[ ! -f $path || -L $path || $type != blob ||
        ! $mode =~ ^100(644|755)$ ||
        $(git hash-object --no-filters -- "$path") != "$blob" ]]; then
    echo "Checked-out review code and current private main must agree on $path." >&2
    exit 1
  fi
  printf '%s\n' "$trusted_entry"
}
for path in \
  .github/workflows/compiler-images.yml \
  .github/scripts/build-compiler-image.sh \
  cli/src/docker/Dockerfile.centos7 \
  cli/src/docker/Dockerfile.alpine; do
  trusted_entry=$(verify_current_file "$path")
  if [[ $(git ls-tree "$source_tree" -- "$path") != "$trusted_entry" ]]; then
    echo "Staged build input differs from current private main: $path" >&2
    exit 1
  fi
done
for path in \
  .github/workflows/promote-compiler-images.yml \
  .github/scripts/validate-compiler-stage.sh \
  .github/scripts/promote-compiler-image.sh \
  .github/scripts/verify-compiler-oci-blobs.py; do
  trusted_entry=$(verify_current_file "$path")
  if [[ $(git ls-tree "$GITHUB_SHA" -- "$path") != "$trusted_entry" ]]; then
    echo "Dispatched promotion policy differs from current private main: $path" >&2
    exit 1
  fi
done

recipe=$(sha256sum cli/src/docker/Dockerfile.centos7 cli/src/docker/Dockerfile.alpine \
  .github/scripts/build-compiler-image.sh | sha256sum | cut -d' ' -f1)
printf 'source_sha=%s\nrecipe_sha256=%s\n' "$source" "$recipe" >> "$GITHUB_OUTPUT"
