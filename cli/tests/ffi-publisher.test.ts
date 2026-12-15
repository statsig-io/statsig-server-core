import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { Readable } from 'node:stream';
import { buffer } from 'node:stream/consumers';
import test, { type TestContext } from 'node:test';
import type { Octokit } from 'octokit';

import {
  prepareAssets,
  uploadAssets,
} from '../src/commands/publishers/ffi-publisher.js';
import { getRootVersion } from '../src/utils/toml_utils.js';

const repository = 'private-statsig-server-core';
const options = { repository, releaseId: 123 };
const version = getRootVersion().toString();

function tempDir(t: TestContext) {
  const dir = mkdtempSync(path.join(tmpdir(), 'ffi-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function fixture(t: TestContext) {
  const dir = tempDir(t);
  const files = ['statsig_ffi.h', `statsig-ffi-${version}-test.zip`].map(
    (name) => {
      const file = path.join(dir, name);
      writeFileSync(file, name);
      return file;
    },
  );
  const assets: { name: string; digest: string; state: string }[] = [];
  const uploads: string[] = [];
  const release = { tag_name: version, assets };
  const repos = {
    async getRelease() {
      return { data: release };
    },
    async uploadReleaseAsset({ name, data }: { name: string; data: Readable }) {
      uploads.push(name);
      const digest =
        'sha256:' +
        createHash('sha256')
          .update(await buffer(data))
          .digest('hex');
      const asset = { name, digest, state: 'uploaded' };
      assets.push(asset);
      return { data: asset };
    },
  };
  const client = { rest: { repos } } as unknown as Octokit;
  const publish = () => uploadAssets(client, files, options);
  return { publish, repos, release, uploads, files };
}

test('a failed upload stops publication and retry only fills gaps', async (t) => {
  const { publish, repos, uploads, files } = fixture(t);
  const upload = repos.uploadReleaseAsset;
  repos.uploadReleaseAsset = async (args) => {
    if (uploads.length === 1) {
      args.data.destroy();
      throw new Error('injected upload failure');
    }
    return upload(args);
  };
  await assert.rejects(publish(), /injected upload failure/);
  repos.uploadReleaseAsset = upload;
  await publish();
  await publish();
  assert.deepEqual(
    uploads,
    files.map((file) => path.basename(file)),
  );
});

test('a 502 placeholder requires reconciliation before retrying the missing upload', async (t) => {
  const { publish, repos, release, uploads, files } = fixture(t);
  const upload = repos.uploadReleaseAsset;
  repos.uploadReleaseAsset = async (args) => {
    if (uploads.length === 1) {
      args.data.destroy();
      const placeholder = {
        id: 789,
        name: args.name,
        state: 'starter',
        size: 0,
        digest: '',
      };
      release.assets.push(placeholder);
      throw new Error('502 Bad Gateway');
    }
    return upload(args);
  };
  await assert.rejects(publish(), /502 Bad Gateway/);
  repos.uploadReleaseAsset = upload;
  await assert.rejects(publish(), (error: Error) => {
    assert.match(error.message, /no upload is active/);
    assert.match(error.message, /releases\/assets\/789/);
    assert.match(error.message, /zero-byte starter/);
    assert.ok(error.message.includes(path.basename(files[1])));
    return true;
  });
  assert.equal(uploads.length, 1);
  assert.equal(release.assets.length, 2);
  // Simulate the maintainer removing only the confirmed stale placeholder.
  release.assets.pop();
  await publish();
  assert.deepEqual(
    uploads,
    files.map((file) => path.basename(file)),
  );
});

test('a successful upload response requires a matching remote asset', async (t) => {
  const { publish, repos, release } = fixture(t);
  const upload = repos.uploadReleaseAsset;
  repos.uploadReleaseAsset = async (args) => {
    const response = await upload(args);
    release.assets.pop();
    return response;
  };
  await assert.rejects(publish(), /Missing release assets/);
});

test('rejects wrong release, incomplete assets and conflicting bytes before writes', async (t) => {
  const { publish, release, uploads, files } = fixture(t);
  release.tag_name = 'wrong';
  await assert.rejects(publish(), /Expected release/);
  release.tag_name = version;
  const asset = {
    name: path.basename(files[1]),
    state: 'starter',
    digest: 'sha256:bad',
  };
  release.assets.push(asset);
  await assert.rejects(publish(), /Incomplete release asset/);
  asset.state = 'uploaded';
  await assert.rejects(publish(), /Checksum mismatch/);
  assert.deepEqual(uploads, []);
});

test('verifies downloaded bytes when GitHub omits the digest', async (t) => {
  const { publish, repos, release, uploads } = fixture(t);
  await publish();
  const asset = release.assets[0];
  asset.digest = '';
  Object.assign(repos, {
    getReleaseAsset: async () => ({ data: Buffer.from(asset.name) }),
  });
  await publish();
  Object.assign(repos, {
    getReleaseAsset: async () => ({ data: Buffer.from('changed') }),
  });
  await assert.rejects(publish(), /Checksum mismatch/);
  assert.equal(uploads.length, 2);
});

test('requires every planned target and produces repeatable archives', (t) => {
  const workingDir = tempDir(t);
  const addTarget = (target: string, name: string) => {
    const dir = path.join(workingDir, target, 'target', 'release');
    mkdirSync(dir, { recursive: true });
    writeFileSync(path.join(dir, name), target);
    writeFileSync(path.join(dir, name + '.sig'), 'signature');
  };
  for (const arch of ['x86_64', 'aarch64']) {
    addTarget(`centos7-${arch}-unknown-linux-gnu`, 'libstatsig_ffi.so');
    addTarget(`alpine-${arch}-unknown-linux-musl`, 'libstatsig_ffi.so');
    addTarget(`${arch}-apple-darwin`, 'libstatsig_ffi.dylib');
  }
  addTarget('x86_64-pc-windows-msvc', 'statsig_ffi.dll');
  const prepare = () => prepareAssets({ workingDir, repository });
  assert.throws(prepare, /Missing FFI target: i686/);
  addTarget('i686-pc-windows-msvc', 'statsig_ffi.dll');
  t.mock.timers.enable({ apis: ['Date'], now: Date.UTC(2026, 1, 1) });
  const files = prepare();
  assert.equal(files.length, 9);
  const bytes = files.map((file) => readFileSync(file));
  t.mock.timers.tick(10000);
  assert.deepEqual(
    prepare().map((file) => readFileSync(file)),
    bytes,
  );
  const preparePublic = () =>
    prepareAssets({ workingDir, repository: 'statsig-server-core' });
  assert.throws(preparePublic, /Missing FFI target: aarch64-pc-windows/);
  addTarget('aarch64-pc-windows-msvc', 'statsig_ffi.dll');
  assert.equal(preparePublic().length, 10);
});
