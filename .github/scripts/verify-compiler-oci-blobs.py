"""Verify every required OCI blob without extracting layers to disk."""

import hashlib
import json
from pathlib import Path
import re
import sys
import tarfile


def verify(archive, manifest_path):
    manifest_bytes = manifest_path.read_bytes()
    manifest = json.loads(manifest_bytes)
    manifest_digest = hashlib.sha256(manifest_bytes).hexdigest()
    required = {f"blobs/sha256/{manifest_digest}": len(manifest_bytes)}
    for descriptor in [manifest["config"], *manifest["layers"]]:
        digest = descriptor["digest"]
        size = descriptor["size"]
        if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest) or type(size) is not int or size <= 0:
            raise ValueError("invalid OCI descriptor")
        path = f"blobs/sha256/{digest.removeprefix('sha256:')}"
        if path in required and required[path] != size:
            raise ValueError(f"conflicting OCI descriptor size for {path}")
        required[path] = size

    metadata = {"index.json", "oci-layout"}
    seen = set()
    with tarfile.open(archive, mode="r|") as entries:
        for entry in entries:
            name = entry.name.removeprefix("./")
            if name in {"blobs", "blobs/sha256"} and entry.isdir():
                continue
            if name in seen or not entry.isreg():
                raise ValueError(f"invalid OCI archive entry {name}")
            if name in metadata and 0 < entry.size < 1024 * 1024:
                with entries.extractfile(entry) as metadata_file:
                    contents = json.load(metadata_file)
                if name == "index.json":
                    manifests = contents["manifests"]
                    if (contents["schemaVersion"] != 2 or len(manifests) != 1
                        or manifests[0]["digest"] != f"sha256:{manifest_digest}"
                        or manifests[0]["size"] != len(manifest_bytes)
                        or manifests[0]["mediaType"] != "application/vnd.oci.image.manifest.v1+json"):
                        raise ValueError("OCI index must point only to the approved manifest")
                elif contents["imageLayoutVersion"] != "1.0.0":
                    raise ValueError("unsupported OCI image layout version")
            elif name in required and entry.size == required[name]:
                with entries.extractfile(entry) as blob:
                    digest = hashlib.file_digest(blob, "sha256").hexdigest()
                if digest != name.rsplit("/", 1)[1]:
                    raise ValueError(f"OCI archive content does not match digest for {name}")
            else:
                raise ValueError(f"unexpected OCI archive entry {name}")
            seen.add(name)

    if missing := (required.keys() | metadata) - seen:
        raise ValueError(f"OCI archive is missing {', '.join(sorted(missing))}")


if __name__ == "__main__":
    try:
        verify(Path(sys.argv[1]), Path(sys.argv[2]))
    except (KeyError, OSError, TypeError, ValueError, tarfile.TarError) as error:
        sys.exit(f"Compiler OCI verification failed: {error}")
