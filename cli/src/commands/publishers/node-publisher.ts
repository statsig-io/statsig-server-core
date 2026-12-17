import {
  ensureEmptyDir,
  getRootedPath,
  listFiles,
} from '@/utils/file_utils.js';
import { Log } from '@/utils/terminal_utils.js';
import { getRootVersion } from '@/utils/toml_utils.js';
import { execFileSync, execSync } from 'child_process';
import fs from 'node:fs';
import path from 'node:path';

import { PublisherOptions } from './publisher-options.js';

/**
 DIR_NAME:
  - FILE_GLOB_PATTERN : DESTINATION_FILE_NAME
 */
const DIR_STRUCTURE = {
  // ------------------------------------------------------------ [Main Package]

  main: {
    'macos-aarch64-apple-darwin-node/**/package.json': 'package.json',
    'macos-aarch64-apple-darwin-node/**/*.d.ts': '.',
    'macos-aarch64-apple-darwin-node/**/*.js': '.',
  },

  // ------------------------------------------------------------ [Platform Specific]
  'aarch64-apple-darwin': {
    'macos-aarch64-apple-darwin-node/**/aarch64-apple-darwin.package.json':
      'package.json',
    'macos-aarch64-apple-darwin-node/**/statsig-node-core.darwin-arm64.node':
      'statsig-node-core.darwin-arm64.node',
  },
  'aarch64-unknown-linux-gnu': {
    'centos7-aarch64-unknown-linux-gnu-node/**/aarch64-unknown-linux-gnu.package.json':
      'package.json',
    'centos7-aarch64-unknown-linux-gnu-node/**/statsig-node-core.linux-arm64-gnu.node':
      'statsig-node-core.linux-arm64-gnu.node',
  },
  'aarch64-unknown-linux-musl': {
    'alpine-aarch64-unknown-linux-musl-node/**/aarch64-unknown-linux-musl.package.json':
      'package.json',
    'alpine-aarch64-unknown-linux-musl-node/**/statsig-node-core.linux-arm64-musl.node':
      'statsig-node-core.linux-arm64-musl.node',
  },
  'i686-pc-windows-msvc': {
    'windows-i686-pc-windows-msvc-node/**/i686-pc-windows-msvc.package.json':
      'package.json',
    'windows-i686-pc-windows-msvc-node/**/statsig-node-core.win32-ia32-msvc.node':
      'statsig-node-core.win32-ia32-msvc.node',
  },
  'x86_64-apple-darwin': {
    'macos-x86_64-apple-darwin-node/**/x86_64-apple-darwin.package.json':
      'package.json',
    'macos-x86_64-apple-darwin-node/**/statsig-node-core.darwin-x64.node':
      'statsig-node-core.darwin-x64.node',
  },
  'x86_64-pc-windows-msvc': {
    'windows-x86_64-pc-windows-msvc-node/**/x86_64-pc-windows-msvc.package.json':
      'package.json',
    'windows-x86_64-pc-windows-msvc-node/**/statsig-node-core.win32-x64-msvc.node':
      'statsig-node-core.win32-x64-msvc.node',
  },
  'aarch64-pc-windows-msvc': {
    'windows-aarch64-pc-windows-msvc-node/**/aarch64-pc-windows-msvc.package.json':
      'package.json',
    'windows-aarch64-pc-windows-msvc-node/**/statsig-node-core.win32-arm64-msvc.node':
      'statsig-node-core.win32-arm64-msvc.node',
  },
  'x86_64-unknown-linux-gnu': {
    'centos7-x86_64-unknown-linux-gnu-node/**/x86_64-unknown-linux-gnu.package.json':
      'package.json',
    'centos7-x86_64-unknown-linux-gnu-node/**/statsig-node-core.linux-x64-gnu.node':
      'statsig-node-core.linux-x64-gnu.node',
  },
  'x86_64-unknown-linux-musl': {
    'alpine-x86_64-unknown-linux-musl-node/**/x86_64-unknown-linux-musl.package.json':
      'package.json',
    'alpine-x86_64-unknown-linux-musl-node/**/statsig-node-core.linux-x64-musl.node':
      'statsig-node-core.linux-x64-musl.node',
  },
};

const PACKAGE_MAPPING = {
  'darwin-arm64': '@statsig/statsig-node-core-darwin-arm64',
  'linux-arm64-gnu': '@statsig/statsig-node-core-linux-arm64-gnu',
  'linux-arm64-musl': '@statsig/statsig-node-core-linux-arm64-musl',
  'win32-ia32-msvc': '@statsig/statsig-node-core-win32-ia32-msvc',
  'darwin-x64': '@statsig/statsig-node-core-darwin-x64',
  'win32-x64-msvc': '@statsig/statsig-node-core-win32-x64-msvc',
  'win32-arm64-msvc': '@statsig/statsig-node-core-win32-arm64-msvc',
  'linux-x64-gnu': '@statsig/statsig-node-core-linux-x64-gnu',
  'linux-x64-musl': '@statsig/statsig-node-core-linux-x64-musl',
};

export async function nodePublish(options: PublisherOptions) {
  const distDir = path.resolve(options.workingDir, 'statsig-node/dist');

  alignNodePackage(options, distDir);
  addOptionalDependenciesToPackageJson(options);
  publishNodePackages(distDir, options);
}

function addOptionalDependenciesToPackageJson(options: PublisherOptions) {
  const distDir = options.workingDir + '/statsig-node/dist';

  Log.stepBegin('Adding optional dependencies to package.json');

  const filepath = path.resolve(distDir, 'main/package.json');

  const binaries = listFiles(distDir, '*.node');

  const contents = fs.readFileSync(filepath, 'utf8');
  const json = JSON.parse(contents);
  const version = json['version'];

  const isPublicRepository = options.repository === 'statsig-server-core';

  const optionalDependencies = {};
  binaries.forEach((binary) => {
    const platform = path
      .basename(binary)
      .match(/statsig-node-core\.(.*)\.node/)?.[1];

    // Skip win32-arm64-msvc in private repo
    if (!isPublicRepository && platform === 'win32-arm64-msvc') {
      Log.stepProgress(`Skipping ${platform} (not published in private repo)`);
      return;
    }

    const optPackage = PACKAGE_MAPPING[platform];
    if (!optPackage) {
      Log.stepProgress(`Failed to find mapping for ${platform}`, 'failure');
    }

    optionalDependencies[optPackage] = version;

    Log.stepProgress(`${platform} mapped to ${optPackage}`);
  });

  json['optionalDependencies'] = optionalDependencies;

  fs.writeFileSync(filepath, JSON.stringify(json, null, 2), 'utf8');

  console.log(JSON.stringify(optionalDependencies, null, 2));

  Log.stepEnd('Updated all package.json files');
}

function alignNodePackage(options: PublisherOptions, distDir: string) {
  Log.title('Aligning Node Packages');

  let allPlatformsAligned = true;

  Object.entries(DIR_STRUCTURE).forEach(([platform, files]) => {
    Log.stepBegin(`Aligning ${platform} files`);

    const platformDir = path.resolve(distDir, platform);

    ensureEmptyDir(platformDir);
    Log.stepProgress(`Empty ${platform} directory created`);

    let allFilesMoved = true;
    Object.entries(files).forEach(([source, destination]) => {
      const files = listFiles(options.workingDir, source);
      if (files.length !== 1 && destination !== '.') {
        allFilesMoved = false;
        Log.stepProgress(
          `Multiple files matched for ${source}, expected 1, found ${files.length}`,
          'failure',
        );
        return;
      }

      for (const file of files) {
        const sourcePath = file;
        const destinationPath = path.resolve(platformDir, destination);
        execFileSync('cp', [sourcePath, destinationPath]);

        Log.stepProgress(`Copied ${source} to ${platform}/${destination}`);
      }
    });

    if (!allFilesMoved) {
      // Windows ARM64 (aarch64-pc-windows-msvc) alignment failure should not fail the entire process
      if (platform === 'aarch64-pc-windows-msvc') {
        Log.stepProgress(
          `Windows ARM64 files not found (may not be built in private repo), skipping`,
        );
        Log.stepEnd(`Skipped ${platform} (files not found)`);
        return;
      }
      
      allPlatformsAligned = false;
      Log.stepEnd(`Failed to move all files for ${platform}`, 'failure');
      return;
    }

    Log.stepEnd(`Moved all files for ${platform}`);
  });

  if (!allPlatformsAligned) {
    Log.stepEnd('Failed to align all platforms', 'failure');
    process.exit(1);
  }
}

function publishNodePackages(distDir: string, options: PublisherOptions) {
  Log.title('Publishing Node Packages');

  let allSubPackagesPublished = true;

  const isPublicRepository = options.repository === 'statsig-server-core';

  const platforms = Object.keys(DIR_STRUCTURE).filter(
    (platform) => platform !== 'main',
  );

  platforms.forEach((platform) => {
    // Skip aarch64-pc-windows-msvc (win32-arm64-msvc) in private repo
    if (!isPublicRepository && platform === 'aarch64-pc-windows-msvc') {
      Log.stepProgress(`Skipping ${platform} (not published in private repo)`);
      return;
    }

    if (!publishIndividual(distDir, platform, options)) {
      allSubPackagesPublished = false;
    }
  });

  let mainPackagePublished = false;
  if (allSubPackagesPublished) {
    mainPackagePublished = publishIndividual(distDir, 'main', options);
  }

  if (!mainPackagePublished) {
    Log.stepEnd('Failed to publish all packages', 'failure');
    process.exit(1);
  }

  Log.stepEnd('Published all packages', 'success');
}

function publishIndividual(
  distDir: string,
  platform: string,
  options: PublisherOptions,
) {
  const platformDir = path.resolve(distDir, platform);

  Log.stepBegin(`Publishing ${platform} package`);

  const version = getRootVersion();
  const isPublicRepository = options.repository === 'statsig-server-core';

  const configPath = getRootedPath('.npmrc');
  const publish = [
    `npm publish`,
    `--registry=https://registry.npmjs.org/`,
    `--userconfig=${configPath}`,
    isPublicRepository ? '--provenance' : '',
    `--access public`,
    version.isBeta() ? `--tag beta` : '',
    version.isRC() ? `--tag rc` : '',
  ];

  const command = publish.join(' ');
  try {
    Log.stepProgress(`Running ${command}`);
    execSync(command, { cwd: platformDir });
    return true;
  } catch {
    Log.stepProgress(`Failed to publish ${platform}`, 'failure');
    return false;
  }
}
