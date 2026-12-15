import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import {
  publishPython,
  validateWheelPlatforms,
} from '../src/commands/publishers/python-publish.js';

const wheel = (platform: string) =>
  `statsig_python_core-0.24.5b2612110204-cp310-abi3-${platform}.whl`;

const otherWheels = [
  'macosx_10_12_x86_64',
  'macosx_11_0_arm64',
  'musllinux_1_2_aarch64',
  'musllinux_1_2_x86_64',
  'win_amd64',
  'win32',
].map(wheel);

const x86 = wheel('manylinux2014_x86_64.manylinux_2_17_x86_64');
const arm = wheel('manylinux_2_17_aarch64.manylinux2014_aarch64');
const reversedX86 = wheel('manylinux_2_17_x86_64.manylinux2014_x86_64');
const reversedArm = wheel('manylinux2014_aarch64.manylinux_2_17_aarch64');

test('publisher rejects identical wheel names from separate artifacts before invoking tools', async (t) => {
  const workingDir = mkdtempSync(path.join(tmpdir(), 'python-publish-'));
  t.after(() => rmSync(workingDir, { recursive: true, force: true }));
  const duplicate = wheel('win32');
  for (const name of [...otherWheels, x86, arm]) {
    writeFileSync(path.join(workingDir, name), 'original');
  }
  mkdirSync(path.join(workingDir, 'another-build'));
  writeFileSync(path.join(workingDir, 'another-build', duplicate), 'different');

  // Keep the test offline even if validation regresses.
  const originalPath = process.env.PATH;
  process.env.PATH = workingDir;
  try {
    await assert.rejects(
      publishPython({
        workingDir,
        package: 'python',
        repository: 'private-statsig-server-core',
        workflowId: '123',
        releaseId: 456,
        skipArtifactDownload: true,
        disregardWorkflowChecks: false,
      }),
      { message: `Unexpected or duplicate wheel: ${duplicate}` },
    );
  } finally {
    process.env.PATH = originalPath;
  }
});

test('accepts the Dec 11 beta wheels and either tag order per architecture', () => {
  for (const linuxX86 of [x86, reversedX86]) {
    for (const linuxArm of [arm, reversedArm]) {
      validateWheelPlatforms([...otherWheels, linuxX86, linuxArm]);
    }
  }
});

test('requires exactly one wheel per supported platform', () => {
  assert.throws(() => validateWheelPlatforms([...otherWheels, arm]), /Missing/);
  assert.throws(
    () => validateWheelPlatforms([...otherWheels, arm, x86, reversedX86]),
    /duplicate/,
  );
});

test('rejects incorrect ABI, incomplete tags, mixed architectures and extra tags', () => {
  for (const invalid of [
    x86.replace('abi3', 'cp310'),
    wheel('manylinux2014_x86_64'),
    wheel('manylinux2014_aarch64.manylinux_2_17_x86_64'),
    wheel('other.manylinux_2_17_x86_64.manylinux2014_x86_64'),
  ]) {
    assert.throws(
      () => validateWheelPlatforms([...otherWheels, arm, invalid]),
      /Unexpected/,
    );
  }
});
