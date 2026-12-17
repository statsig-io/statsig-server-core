import {
  getArchInfo,
  getDockerPackageBuildImage,
  isLinux,
} from '@/utils/docker_utils.js';
import { BASE_DIR, getRootedPath } from '@/utils/file_utils.js';
import { Log } from '@/utils/terminal_utils.js';
import { execFileSync, execSync } from 'child_process';

import { BuilderOptions } from './builder-options.js';

export function buildNode(options: BuilderOptions) {
  Log.title(`Building statsig-node`);

  const { docker } = getArchInfo(options.arch);
  const tag = getDockerPackageBuildImage(
    options.os,
    options.arch,
    options.docker && options.skipDockerBuild,
  );
  const nodeDir = getRootedPath('statsig-node');

  const outDirPath = options.outDir ?? './build';

  Log.stepBegin(`Building statsig-node`);
  Log.stepProgress(`Docker: ${docker}`);
  Log.stepProgress(`Tag: ${tag}`);
  Log.stepProgress(`NodeDir: ${nodeDir}`);
  Log.stepEnd(`OutDir: ${outDirPath}`);

  const isMusl = options.target?.includes('musl');
  const isGnu = options.target?.includes('gnu');

  const nodeCommand = [
    'pnpm exec napi build',
    '--platform',
    '--js statsig-generated.js',
    '--dts statsig-generated.d.ts',
    isMusl ? '--cross-compile' : '',
    isGnu ? '--use-napi-cross' : '',
    options.release ? '--release --strip' : '',
    options.target ? `--target ${options.target}` : '',
    `--output-dir src/lib`,
    `&& node scripts/patch-generated.js`,
    `&& tsc --outDir ${outDirPath} --project src/lib/tsconfig.json`,
    `&& cp package.json ${outDirPath}`,
    `&& cp scripts/* ${outDirPath}`,
    `&& cp src/lib/*.js ${outDirPath}`,
    `&& cp src/lib/*.d.ts ${outDirPath}`,
    `&& mv src/lib/*.node ${outDirPath}`,
    options.target
      ? ` && cp npm/${options.target}.package.json ${outDirPath}`
      : '',
  ].join(' ');

  Log.stepBegin(`Executing build command`);

  if (isLinux(options.os) && options.docker) {
    // The build image's entrypoint is `sh -c`, so the last argument runs inside the container.
    const dockerArgs = [
      'run',
      '--rm',
      ...(options.skipDockerBuild && process.env.GITHUB_ACTIONS === 'true' ? ['--pull=never'] : []),
      '--platform',
      docker,
      '-v',
      `${BASE_DIR}:/app`,
      '-v',
      '/tmp:/tmp',
      '-v',
      '/tmp/statsig-server-core/cargo-registry:/usr/local/cargo/registry',
      '-v',
      '/tmp/statsig-server-core/root-cargo-registry:/root/.cargo/registry',
      '-v',
      '/tmp/statsig-server-core/npm-cache:/root/.npm',
      tag,
      `cd /app/statsig-node && ${nodeCommand}`, // && while true; do echo "wait..."; sleep 1000; done
    ];
    Log.stepProgress(`docker ${dockerArgs.join(' ')}`);
    execFileSync('docker', dockerArgs, { cwd: nodeDir, stdio: 'inherit' });
  } else {
    Log.stepProgress(nodeCommand);
    execSync(nodeCommand, { cwd: nodeDir, stdio: 'inherit' });
  }

  Log.stepEnd(`Built statsig-node`);
}
