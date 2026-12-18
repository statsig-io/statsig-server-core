import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test, { type TestContext } from 'node:test';
import {
  buildFfiHelper,
  detectTarget,
  validateWindowsFfi,
  validateWindowsFfiArtifacts,
  windowsCargoTargetArgs,
} from '../src/utils/ffi_utils.js';

function peHeader(machine: number) {
  const dll = Buffer.alloc(512);
  dll.write('MZ');
  dll.writeUInt32LE(128, 0x3c);
  dll.write('PE', 128);
  dll.writeUInt16LE(machine, 132);
  dll.writeUInt16LE(machine === 0x014c ? 224 : 240, 148);
  dll.writeUInt16LE(0x2002, 150);
  dll.writeUInt16LE(machine === 0x014c ? 0x10b : 0x20b, 152);
  return dll;
}

test('uses the Windows target for each supported architecture alias', () => {
  const options = {
    os: 'windows',
    release: true,
    docker: false,
    skipDockerBuild: true,
    outDir: 'build',
  } as const;
  const targets = {
    x86: 'i686',
    amd64: 'x86_64',
    x64: 'x86_64',
    x86_64: 'x86_64',
    arm64: 'aarch64',
    aarch64: 'aarch64',
    aarch_64: 'aarch64',
  };
  for (const arch of Object.keys(targets) as (keyof typeof targets)[]) {
    const target = `${targets[arch]}-pc-windows-msvc`;
    assert.equal(detectTarget({ ...options, arch }), target);
    assert.deepEqual(windowsCargoTargetArgs(target), [
      '--target',
      target,
      '--target-dir',
      'target',
    ]);
  }
  assert.throws(
    () => buildFfiHelper({ ...options, arch: 'x86', target: 'unknown' }),
    /Unsupported Windows FFI target/,
  );
});

test('rejects a host x64 build in the i686 release before signing', () => {
  const x64 = peHeader(0x8664);
  assert.throws(
    () => validateWindowsFfi('i686-pc-windows-msvc', x64),
    /0x8664/,
  );
  validateWindowsFfi('i686-pc-windows-msvc', peHeader(0x014c));
  validateWindowsFfi('x86_64-pc-windows-msvc', x64);
  validateWindowsFfi('aarch64-pc-windows-msvc', peHeader(0xaa64));
});

test('rejects truncated binaries and invalid PE headers', () => {
  const invalid = peHeader(0x014c);
  invalid.write('xx', 128);
  const exe = peHeader(0x014c);
  exe.writeUInt16LE(2, 150);
  const wrongBitness = peHeader(0x014c);
  wrongBitness.writeUInt16LE(0x20b, 152);
  for (const dll of [
    Buffer.alloc(0),
    invalid.subarray(0, 130),
    peHeader(0x014c).subarray(0, 155),
    invalid,
    exe,
    wrongBitness,
  ]) {
    assert.throws(
      () => validateWindowsFfi('i686-pc-windows-msvc', dll),
      /Invalid PE/,
    );
  }
});

function artifacts(t: TestContext, source = 'ffi') {
  const dir = mkdtempSync(join(tmpdir(), 'windows-ffi-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  function write(arch: string, machine: number, outer = arch, prefix = '') {
    const folder = join(
      dir,
      prefix,
      `windows-${outer}-pc-windows-msvc-${source}`,
      'target',
      `${arch}-pc-windows-msvc`,
      'release',
    );
    mkdirSync(folder, { recursive: true });
    writeFileSync(join(folder, 'statsig_ffi.dll'), peHeader(machine));
  }
  return { dir, write };
}

test('validates staged Windows DLLs even on a publish retry', (t) => {
  const { dir, write } = artifacts(t);
  for (const pkg of ['python', 'node', 'go', 'analyze']) {
    validateWindowsFfiArtifacts(dir, pkg);
  }
  write('x86_64', 0x8664);
  assert.throws(
    () => validateWindowsFfiArtifacts(dir, 'java'),
    /Missing.*i686/,
  );
  write('i686', 0x8664);
  for (const pkg of ['dotnet', 'java', 'ffi', 'php']) {
    assert.throws(() => validateWindowsFfiArtifacts(dir, pkg), /0x8664/);
  }
  write('i686', 0x014c);
  for (const pkg of ['dotnet', 'java', 'ffi', 'php']) {
    validateWindowsFfiArtifacts(dir, pkg);
  }
  write('aarch64', 0xaa64);
  validateWindowsFfiArtifacts(dir, 'ffi');
  write('aarch64', 0x8664);
  assert.throws(() => validateWindowsFfiArtifacts(dir, 'ffi'), /0x8664/);
});

test('requires the C++ build for C++ release assets', (t) => {
  const { dir, write } = artifacts(t, 'cpp');
  write('x86_64', 0x8664);
  write('i686', 0x8664);
  assert.throws(() => validateWindowsFfiArtifacts(dir, 'cpp'), /0x8664/);
  write('i686', 0x014c);
  validateWindowsFfiArtifacts(dir, 'cpp');
  assert.throws(() => validateWindowsFfiArtifacts(dir, 'java'), /Unexpected/);
});

test('rejects conflicting target labels and duplicate DLLs', (t) => {
  const { dir, write } = artifacts(t);
  write('x86_64', 0x8664);
  write('i686', 0x014c);
  write('x86_64', 0x8664, 'i686');
  assert.throws(() => validateWindowsFfiArtifacts(dir, 'java'), /Unexpected/);

  const duplicate = artifacts(t);
  duplicate.write('i686', 0x014c);
  duplicate.write('i686', 0x014c, 'i686', 'other');
  assert.throws(
    () => validateWindowsFfiArtifacts(duplicate.dir, 'dotnet'),
    /Duplicate/,
  );
});
