import { getRootedPath } from '@/utils/file_utils.js';
import {
  downloadReleaseAsset,
  getOctokit,
  uploadReleaseAsset,
} from '@/utils/octokit_utils.js';
import { mapAssetsToTargets, zipAndMoveAssets } from '@/utils/publish_utils.js';
import { Log } from '@/utils/terminal_utils.js';
import { getRootVersion } from '@/utils/toml_utils.js';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import type { Octokit } from 'octokit';

import type { PublisherOptions } from './publisher-options.js';

export async function ffiPublish(options: PublisherOptions) {
  const files = prepareAssets(options);
  await uploadAssets(await getOctokit(), files, options);
}

export function prepareAssets({
  workingDir,
  repository,
}: Pick<PublisherOptions, 'workingDir' | 'repository'>) {
  const mappedAssets = mapAssetsToTargets(workingDir);
  // The mapper detects incomplete pairs, but a missing job leaves no files at all.
  const matrix = JSON.parse(
    readFileSync(getRootedPath('.github/build_matrix_v2.json'), 'utf8'),
  );
  const targets = new Set(mappedAssets.map((asset) => asset.target));
  for (const { os, target, runner } of matrix.config) {
    // Match the private runner exclusion in .github/build_plan.py.
    if (
      repository === 'private-statsig-server-core' &&
      runner === 'windows-11-arm'
    ) {
      continue;
    }
    const name = target.includes('linux') ? `${os}-${target}` : target;
    if (!targets.has(name)) {
      throw new Error(`Missing FFI target: ${name}`);
    }
  }

  // ZIP timestamps must be stable when repackaging the same signed binaries.
  return zipAndMoveAssets(mappedAssets, workingDir, new Date(1980, 0, 1));
}

function sha256(bytes: Buffer) {
  return 'sha256:' + createHash('sha256').update(bytes).digest('hex');
}

export async function uploadAssets(
  octokit: Octokit,
  files: string[],
  { repository, releaseId }: Pick<PublisherOptions, 'repository' | 'releaseId'>,
) {
  const version = getRootVersion().toString();
  const expected = files.map((file) => ({
    file,
    name: path.basename(file),
    digest: sha256(readFileSync(file)),
  }));

  async function checkRelease() {
    const { data } = await octokit.rest.repos.getRelease({
      owner: 'statsig-io',
      repo: repository,
      release_id: releaseId,
    });
    if (data.tag_name !== version) {
      throw new Error(`Expected release ${version}, got ${data.tag_name}`);
    }

    const missing: string[] = [];
    for (const { file, name, digest } of expected) {
      const asset = data.assets.find((item) => item.name === name);
      if (!asset) {
        missing.push(file);
        continue;
      }
      // A failed upload and a concurrent writer can both leave a starter.
      const state: string = asset.state;
      if (state === 'starter' && asset.size === 0) {
        throw new Error(
          `Incomplete release asset: ${name} on ${version}. Confirm no upload is active ` +
            `for release ${releaseId}. Recheck GET /repos/statsig-io/${repository}/releases/assets/${asset.id}. ` +
            'Only if it is still the same zero-byte starter, have a maintainer remove ' +
            'that placeholder by ID and rerun the FFI job with the same artifacts.',
        );
      }
      if (state !== 'uploaded') {
        throw new Error(`Incomplete release asset: ${name}`);
      }
      let remoteDigest = 'digest' in asset && asset.digest;
      if (!remoteDigest) {
        const bytes = await downloadReleaseAsset(octokit, repository, asset.id);
        remoteDigest = sha256(Buffer.from(bytes));
      }
      if (remoteDigest !== digest) {
        throw new Error(`Checksum mismatch for ${name} on ${version}`);
      }
    }
    return missing;
  }

  // Check every existing asset before writing anything on a retry.
  const missing = await checkRelease();
  for (const file of missing) {
    Log.stepProgress(`Uploading ${file}`);
    const { error } = await uploadReleaseAsset(
      octokit,
      repository,
      releaseId,
      file,
    );
    if (error) {
      throw new Error(`Failed to upload ${path.basename(file)}: ${error}`);
    }
  }
  if (missing.length) {
    const remaining = await checkRelease();
    if (remaining.length) {
      throw new Error(`Missing release assets: ${remaining.join(', ')}`);
    }
  }
  for (const { name, digest } of expected) {
    Log.stepProgress(`Verified ${name} ${digest}`);
  }
  Log.stepEnd(`Verified FFI assets for ${version}`);
}
