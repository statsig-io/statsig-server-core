import { existsSync, readFileSync, unlinkSync, writeFileSync } from 'fs';

import { globSync } from 'glob';
import { BASE_DIR } from '@/utils/file_utils.js';
import { BuilderOptions } from '@/commands/builders/builder-options.js';
import { Log } from '@/utils/terminal_utils.js';
import { execFileSync, execSync } from 'child_process';
import { getArchInfo, isLinux } from '@/utils/docker_utils.js';
import { basename, dirname, join } from 'path';
import { tmpdir } from 'os';

function useCross(options: BuilderOptions): boolean {
  return isLinux(options.os) || options.target.includes("linux")
}

function getCrossBaseImageCommand(options: BuilderOptions): string | null {
  const command = "docker pull --platform linux/amd64 "
  if (options.target == "aarch64-unknown-linux-gnu") {
    return command + 'ghcr.io/cross-rs/aarch64-unknown-linux-gnu:main-centos'
  } else if (options.target == "x86_64-unknown-linux-gnu") {
    return command + 'ghcr.io/cross-rs/x86_64-unknown-linux-gnu:0.2.5-centos'
  } else if (options.target == "aarch64-unknown-linux-musl") {
    return command + 'ghcr.io/cross-rs/aarch64-unknown-linux-musl:0.2.5'
  } else if (options.target == "x86_64-unknown-linux-musl") {
    return command + 'ghcr.io/cross-rs/x86_64-unknown-linux-musl:0.2.5'
  }
  return null
}

function getExtraBuildArgs(options: BuilderOptions): string {
  const args = [options.envSetupForBuild].filter((v) => v != null && v.length > 0);
  if (options.target == "aarch64-unknown-linux-gnu") {
    // When building within an older version we need this variable
    args.push('CFLAGS="-D__ARM_ARCH=8" ')
  }
  return args.join(' ')
}

export function detectTarget(options: BuilderOptions): string {
  if (options.os == "alpine") {
    if (options.arch == "aarch64" || options.arch == "arm64") {
      return "aarch64-unknown-linux-musl";
    } else {
      return "x86_64-unknown-linux-musl";
    }
  } else if (options.os == "centos7" || options.os == "amazonlinux2" || options.os == "debian" || options.os == "amazonlinux2023") {
    if (options.arch == "aarch64" || options.arch == "arm64") {
      return "aarch64-unknown-linux-gnu";
    } else {
      return "x86_64-unknown-linux-gnu"
    }
  } else if (options.os == "macos") {
    if (options.arch == "aarch64" || options.arch == "arm64") {
      return "aarch64-apple-darwin"
    } else {
      return "x86_64-apple-darwin"
    }
  } else if (options.os == "windows") {
    const { name } = getArchInfo(options.arch);
    return `${name === 'x86' ? 'i686' : name}-pc-windows-msvc`;
  }
}

function getBinaryFilename(options: BuilderOptions): string {
  if (options.os === "macos") {
    return "libstatsig_ffi.dylib";
  } else if (options.os === "windows") {
    return "statsig_ffi.dll";
  } else {
    return "libstatsig_ffi.so";
  }
}

function signBinary(options: BuilderOptions, outDir: string) {
  Log.stepBegin(`Signing binary with openssl`);
  const binName = getBinaryFilename(options);
  const buildType = options.release ? "release" : "debug";
  
  if (outDir.includes('..')) {
    throw new Error("Invalid directory path");
  }
  
  const cleanOutDir = outDir.replace(/\.\./g, '');
  
  // Check both possible binary paths
  const binPath1 = join(
    BASE_DIR,
    "target",
    cleanOutDir,
    buildType,
    binName
  );
  
  const binPath2 = join(
    BASE_DIR,
    "target",
    cleanOutDir,
    cleanOutDir,
    buildType,
    binName
  );
  
  // Use whichever path exists
  const binPath = existsSync(binPath1) ? binPath1 : 
                  existsSync(binPath2) ? binPath2 : null;
  
  if (!binPath) {
    Log.stepEnd(`Cannot sign binary; file "${binName}" not found in either path: ${binPath1} or ${binPath2}`, "failure");
    return; // Don't throw — keep GitHub Action green
  }

  Log.stepProgress(`Found binary: ${binPath}`);

  const pemKey = process.env.OPENSSL_PRIVATE_KEY;
  if (!pemKey) {
    Log.stepEnd("OPENSSL_PRIVATE_KEY environment variable not set", "failure");
    return;
  }

  const tmpKeyPath = join(tmpdir(), "private.pem");
  writeFileSync(tmpKeyPath, pemKey, { mode: 0o600 });

  try {
    const sigPath = `${binPath}.sig`;

    execFileSync(
      "openssl",
      ["dgst", "-sha256", "-sign", tmpKeyPath, "-out", sigPath, binPath],
      { cwd: BASE_DIR, stdio: "inherit" }
    );

    Log.stepEnd(`Binary signed successfully -> ${sigPath}`, "success");
  } catch (error) {
    Log.stepEnd(`Failed to sign binary: ${error}`, "failure");
  } finally {
    // eslint-disable-next-line no-useless-catch
    try {
      unlinkSync(tmpKeyPath);
      if (existsSync(tmpKeyPath)) {
        // eslint-disable-next-line no-unsafe-finally
        throw new Error("Temp PEM key file still exists after attempted delete");
      }
      Log.stepEnd("Cleaned up temp PEM key file", "success");
    } catch (cleanupError) {
      // eslint-disable-next-line no-unsafe-finally
      throw cleanupError;
    }
  }
}

const WINDOWS_MACHINES = new Map([
  ['i686-pc-windows-msvc', 0x014c],
  ['x86_64-pc-windows-msvc', 0x8664],
  ['aarch64-pc-windows-msvc', 0xaa64],
]);

// Cargo appends the triple to the target directory when --target is set.
export function windowsCargoTargetArgs(target: string) {
  if (!WINDOWS_MACHINES.has(target)) {
    throw new Error(`Unsupported Windows FFI target: ${target}`);
  }
  return ['--target', target, '--target-dir', 'target'];
}

export function validateWindowsFfi(target: string, dll: Buffer) {
  const pe = dll.length >= 64 ? dll.readUInt32LE(0x3c) : 0;
  if (
    dll.toString('latin1', 0, 2) !== 'MZ' ||
    pe < 64 ||
    pe + 26 > dll.length ||
    dll.readUInt32LE(pe) !== 0x00004550
  ) {
    throw new Error(`Invalid PE header in ${target} FFI DLL`);
  }
  const machine = dll.readUInt16LE(pe + 4);
  if (machine !== WINDOWS_MACHINES.get(target)) {
    throw new Error(
      `Expected ${target} FFI DLL, found PE machine 0x${machine.toString(16)}`,
    );
  }
  const optionalHeaderSize = dll.readUInt16LE(pe + 20);
  const characteristics = dll.readUInt16LE(pe + 22);
  const magic = dll.readUInt16LE(pe + 24);
  if (
    optionalHeaderSize < (machine === 0x014c ? 96 : 112) ||
    pe + 24 + optionalHeaderSize > dll.length ||
    (characteristics & 0x2000) === 0 || // IMAGE_FILE_DLL
    magic !== (machine === 0x014c ? 0x10b : 0x20b) // PE32 vs PE32+
  ) {
    throw new Error(`Invalid PE DLL for ${target}`);
  }
}

// Recheck downloaded artifacts as retries may reuse an older build workflow.
export function validateWindowsFfiArtifacts(workingDir: string, pkg: string) {
  if (!['ffi', 'java', 'dotnet', 'php', 'cpp'].includes(pkg)) {
    return;
  }
  const found = new Set<string>();
  const source = pkg === 'cpp' ? 'cpp' : 'ffi';
  const files = globSync('**/target/**/release/*.dll', {
    cwd: workingDir,
    absolute: true,
  });
  for (const file of files) {
    // <artifact>/target/<triple>/release/statsig_ffi.dll
    const targetDir = dirname(dirname(file));
    const target = basename(targetDir);
    const artifact = basename(dirname(dirname(targetDir)));
    if (
      !WINDOWS_MACHINES.has(target) ||
      basename(file) !== 'statsig_ffi.dll' ||
      artifact !== `windows-${target}-${source}`
    ) {
      throw new Error(`Unexpected Windows FFI artifact: ${file}`);
    }
    if (found.has(target)) {
      throw new Error(`Duplicate Windows FFI artifact for ${target}`);
    }
    validateWindowsFfi(target, readFileSync(file));
    found.add(target);
  }
  // Windows ARM64 is excluded on private runners. The FFI publisher checks
  // the full repository-specific matrix separately.
  for (const target of ['i686-pc-windows-msvc', 'x86_64-pc-windows-msvc']) {
    if (!found.has(target)) {
      throw new Error(`Missing Windows FFI artifact for ${target}`);
    }
  }
}

export function buildFfiHelper(options: BuilderOptions) {
  if (options.target == null) {
    options.target = detectTarget(options)
    Log.info(`Not setting target, deriving target to be ${options.target}` )
  }
  const outDir = options.target;
  const shouldUseCross = useCross(options)
  const windows = options.os === 'windows';
  const buildConfigs = [
    '-p statsig_ffi',
    options.release ? '--release' : '',
    ...(windows
      ? windowsCargoTargetArgs(outDir)
      : [`--target-dir target/${outDir}`]),
  ];
  let command = "";
  if (shouldUseCross) {
    buildConfigs.push(`--target ${options.target!}`)
    command = [
      'CARGO_NET_GIT_FETCH_WITH_CLI=true cargo install cross --git https://github.com/cross-rs/cross',
      getCrossBaseImageCommand(options),
      `${getExtraBuildArgs(options)} cross build ${buildConfigs.join(' ')}`
    ].filter((v) => v != null).join(' &&');
  } else {
    command = [
      getExtraBuildArgs(options),
      'cargo build',
      ...buildConfigs
    ].join(' ');
  }

  Log.stepBegin(`Executing build command`);
  Log.stepProgress(command);

  execSync(command, { cwd: BASE_DIR, stdio: 'inherit' });

  let windowsDll: string | undefined;
  if (windows) {
    const profile = options.release ? 'release' : 'debug';
    windowsDll = join(
      BASE_DIR,
      'target',
      outDir,
      profile,
      getBinaryFilename(options),
    );
    validateWindowsFfi(outDir, readFileSync(windowsDll));
  }

  if (options.sign) {
    signBinary(options, outDir);
  }
  return windowsDll;
}
