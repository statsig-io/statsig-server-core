import assert from 'node:assert/strict';
import test from 'node:test';
import type { Octokit } from 'octokit';

import { getWorkflowRunArtifacts } from '../src/utils/octokit_utils.js';

const windows = ['i686', 'x86_64', 'aarch64'].map(
  (arch) => `windows-${arch}-pc-windows-msvc`,
);
const mac = 'macos-aarch64-apple-darwin';
const names = [...windows, mac].flatMap((target) =>
  ['java', 'dotnet', 'cpp', 'ffi', 'node'].map((pkg) => `${target}-${pkg}`),
);

async function selected(pkg: string) {
  const actions = {
    async listWorkflowRunArtifacts() {
      const artifacts = names.map((name, id) => ({ id, name }));
      return {
        status: 200,
        data: { artifacts, total_count: artifacts.length },
      };
    },
  };
  const result = await getWorkflowRunArtifacts(
    { rest: { actions } } as unknown as Octokit,
    {
      package: pkg,
      repository: 'private-statsig-server-core',
      workflowId: '1',
    },
  );
  return result.artifacts.map(({ name }) => name);
}

test('Java and NuGet select only the canonical Windows FFI DLLs', async () => {
  for (const pkg of ['java', 'dotnet']) {
    assert.deepEqual(await selected(pkg), [
      ...windows.map((target) => target + '-ffi'),
      mac + '-' + pkg,
      mac + '-ffi',
    ]);
  }
});

test('preserves other publishers and the size report', async () => {
  for (const pkg of ['php', 'ffi', 'go', 'cpp', 'node']) {
    const source = ['cpp', 'node'].includes(pkg) ? pkg : 'ffi';
    assert.deepEqual(
      await selected(pkg),
      [...windows, mac].map((target) => target + '-' + source),
    );
  }
  assert.deepEqual(await selected('analyze'), names);
});
