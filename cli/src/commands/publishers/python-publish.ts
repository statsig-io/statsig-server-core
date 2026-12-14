import { listFiles } from '@/utils/file_utils.js';
import { Log } from '@/utils/terminal_utils.js';
import { execSync } from 'child_process';
import path from 'node:path';

import { PublisherOptions } from './publisher-options.js';

const REQUIRED_PLATFORMS = [
  'macosx_10_12_x86_64',
  'macosx_11_0_arm64',
  'manylinux_2_17_aarch64.manylinux2014_aarch64',
  'manylinux_2_17_x86_64.manylinux2014_x86_64',
  'musllinux_1_2_aarch64',
  'musllinux_1_2_x86_64',
  'win_amd64',
  'win32',
];

// A wheel can list equivalent platform tags in either order.
function platformKey(platform: string) {
  return platform.split('.').sort().join('.');
}

export function validateWheelPlatforms(basenames: string[]) {
  const missing = new Set(REQUIRED_PLATFORMS.map(platformKey));
  for (const basename of basenames) {
    const match = /-cp\d+-abi3-([^-]+)\.whl$/.exec(basename);
    if (!match || !missing.delete(platformKey(match[1]))) {
      throw new Error(`Unexpected or duplicate wheel: ${basename}`);
    }
  }
  if (missing.size > 0) {
    throw new Error(
      `Missing wheel platforms: ${Array.from(missing).join(', ')}`,
    );
  }
}

export async function publishPython(options: PublisherOptions) {
  Log.stepBegin('Uploading to PyPI');

  Log.stepBegin('Listing files to upload');

  const wheelsToUpload = listFiles(
    options.workingDir,
    'statsig_python_core*.whl',
  ).filter((file) => !file.endsWith('-win_arm64.whl'));
  validateWheelPlatforms(wheelsToUpload.map((file) => path.basename(file)));
  for (const file of wheelsToUpload) {
    Log.stepProgress(`Found file ${file}`);
  }

  Log.stepEnd('Finished listing files');

  const { maturinVersion, pythonVersion, pipVersion } = getToolInfo();
  Log.stepProgress(`Maturin: ${maturinVersion}`);
  Log.stepProgress(`Python: ${pythonVersion}`);
  Log.stepEnd(`Pip: ${pipVersion}`);

  const command = [
    'maturin upload',
    '--non-interactive',
    '--skip-existing',
    '--verbose',
    ...wheelsToUpload.map((file) => `${file}`),
  ].join(' ');

  Log.stepBegin('Uploading Wheels to PyPI');
  try {
    execSync(command, { cwd: options.workingDir, stdio: 'inherit' });
    Log.stepEnd('Successfully uploaded wheels to PyPI');
  } catch (e) {
    console.error(e);
    process.exit(1);
  }

  const source = listFiles(
    options.workingDir,
    'statsig_python_core*.tar.gz',
  ).pop();

  if (!source) {
    Log.stepEnd('No source distribution found', 'failure');
    process.exit(1);
  }

  Log.stepBegin('Uploading Source Distribution to PyPI');
  Log.stepProgress(source);
  const sourceCommand = [
    'maturin upload',
    '--non-interactive',
    '--skip-existing',
    '--verbose',
    source,
  ].join(' ');

  Log.stepProgress(`Running: ${sourceCommand}`);
  execSync(sourceCommand, { cwd: options.workingDir, stdio: 'inherit' });
  Log.stepEnd('Successfully uploaded source distribution to PyPI');
}

function getToolInfo() {
  const maturinVersion = execSync('maturin --version').toString().trim();
  const pythonVersion = execSync('python3 --version').toString().trim();
  const pipVersion = execSync('pip3 --version').toString().trim();
  return {
    maturinVersion,
    pythonVersion,
    pipVersion,
  };
}
