#!/usr/bin/env bash
# Builds the Windows Java JARs, NuGet native packages and FFI ZIPs from the staged
# DLLs, then extracts the DLL from each archive into build/packaged/<kind>-<arch>.
# Nothing is signed or uploaded.
set -euo pipefail

# Relative paths throughout: Git Bash on Windows does not rewrite every argument form.
cd "$(dirname "$0")/../.."
out="build/packaged"
mkdir -p "$out"

extract_one() {
  local archive="$1" entry="$2" dest="$3"
  mkdir -p "$dest"
  if command -v unzip >/dev/null; then
    unzip -q -o "$archive" "$entry" -d "$dest"
  else
    # Windows runners ship 7-Zip but not unzip.
    7z x -y -bso0 -bsp0 "-o$dest" "$archive" "$entry"
  fi
  test -f "$dest/$entry"
  echo "Extracted $entry from $(basename "$archive")"
}

single() {
  local matches=("$@")
  if [[ ${#matches[@]} -ne 1 || ! -f "${matches[0]}" ]]; then
    echo "Expected exactly one archive, found: ${matches[*]}" >&2
    exit 1
  fi
  echo "${matches[0]}"
}

# target triple : architecture label : NuGet runtime identifier
for spec in "i686-pc-windows-msvc:x86:win-x86" "x86_64-pc-windows-msvc:x64:win-x64"; do
  IFS=: read -r target arch rid <<<"$spec"

  (cd statsig-java && ./gradlew --no-daemon -q "${target}Jar")
  jar="$(single statsig-java/build/libs/*-"$target".jar)"
  extract_one "$jar" "native/$target/statsig_ffi.dll" "$out/java-$arch"

  (cd statsig-dotnet && dotnet pack "src/Native/Statsig.NativeAssets.$rid.csproj" \
    -c Release -o "../$out/nupkgs-$arch" --nologo -v quiet)
  nupkg="$(single "$out/nupkgs-$arch"/Statsig.NativeAssets."$rid".*.nupkg)"
  extract_one "$nupkg" "runtimes/$rid/native/libstatsig_ffi.dll" "$out/dotnet-$arch"

  # The FFI publisher zips the DLL with its signature; signing needs the release key,
  # so only the DLL goes in here. The ZIP code path is the publisher's own.
  stage="$out/ffi-stage-$arch"
  mkdir -p "$stage"
  cp "target/$target/release/statsig_ffi.dll" "$stage/"
  zip_path="$out/statsig-ffi-$target.zip"
  (cd cli && STAGE="../$stage" ZIP="../$zip_path" pnpm exec tsx -e \
    "import('./src/utils/file_utils.ts').then((m) => m.zipDirectory(process.env.STAGE, process.env.ZIP, new Date(1980, 0, 1)))")
  extract_one "$zip_path" "statsig_ffi.dll" "$out/ffi-$arch"
done
