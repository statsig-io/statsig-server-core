import { buildFfiHelper } from '@/utils/ffi_utils.js';
import { BASE_DIR } from '@/utils/file_utils.js';
import { setGitHubOutput } from '@/utils/git_utils.js';
import { Log } from '@/utils/terminal_utils.js';
import { execFileSync } from 'child_process';
import { existsSync, renameSync } from 'fs';
import path from 'path';

import { BuilderOptions } from './builder-options.js';

const NIF_VERSION = 'nif-2.15';
// Cargo names the library per platform; Rustler expects the renamed file to end in .so.
const BUILT_LIBRARY_NAMES = [
  'statsig_elixir.dll',
  'libstatsig_elixir.dylib',
  'libstatsig_elixir.so',
];

export function buildElixir(options: BuilderOptions) {
  options.subProject = 'statsig_elixir';
  const env = { ...process.env };
  if (options.os != 'windows') {
    env.RUSTFLAGS = '-C target-feature=-crt-static';
  }

  execAndLogSync(
    'cargo',
    [
      'build',
      '--release',
      '-p',
      'statsig_elixir',
      '--target-dir',
      `target/${options.target}`,
    ],
    { env },
  );

  const binPath = path.join(BASE_DIR, `target/${options.target}/release`);
  const isGHAction = process.env.GH_APP_ID != null;
  if (isGHAction) {
    const version = getStatsigRustVersion();
    const renamedFile = `libstatsig_elixir-v${version}-${NIF_VERSION}-${options.target}.so`; // This is deliberately done, we need .so for Rustler
    Log.stepBegin('Rename binary file');
    for (const name of BUILT_LIBRARY_NAMES) {
      const builtPath = path.join(binPath, name);
      if (!existsSync(builtPath)) {
        console.warn(`Skip ${name}: not found in ${binPath}`);
        continue;
      }
      Log.stepProgress(`mv ${builtPath} ${renamedFile}`);
      renameSync(builtPath, path.join(binPath, renamedFile));
      setGitHubOutput('file-name', renamedFile);
    }
    Log.stepEnd('Rename binary file');
  }

  Log.stepEnd(`Built statsig-elixir`);
}

// Equivalent of `cargo pkgid | cut -d# -f2 | cut -d@ -f2`.
function getStatsigRustVersion(): string {
  const pkgid = execFileSync('cargo', ['pkgid'], {
    cwd: path.join(BASE_DIR, 'statsig-rust'),
  })
    .toString()
    .trim();
  return pkgid.split('#').pop()!.split('@').pop()!;
}

function execAndLogSync(
  file: string,
  args: string[],
  opts: { env?: NodeJS.ProcessEnv } = {},
) {
  Log.stepProgress(`${file} ${args.join(' ')}`);
  execFileSync(file, args, { cwd: BASE_DIR, stdio: 'inherit', env: opts.env });
}
