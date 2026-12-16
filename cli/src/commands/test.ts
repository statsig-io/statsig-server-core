import {
  Arch,
  OS,
  buildDockerImage,
  getArchInfo,
  getDockerImageTag,
  isLinux,
} from "@/utils/docker_utils.js";
import { BASE_DIR } from "@/utils/file_utils.js";
import { Log } from "@/utils/terminal_utils.js";
import { execFileSync, execSync } from "child_process";

import { CommandBase } from "./command_base.js";

const DEFAULT_FILTER = {
  python: "tests/",
};

const BUILD_COMMANDS: Record<string, string> = {
  node: [
    `pnpm install --dir statsig-node`,
    "./tore build node --no-docker",
  ].join(" && "),

  python: [
    "cd statsig-pyo3",
    "maturin build --profile release",
    "pip install pytest-rerunfailures uvloop",
    "pip install ../target/wheels/statsig_python_core*.whl --force-reinstall",
    "cd ..",
  ].join(" && "),
};

const TEST_COMMANDS: Record<string, string> = {
  dotnet: [
    "cargo build -p statsig_ffi",

    "rm -rf statsig-dotnet/runtimes",
    "mkdir -p statsig-dotnet/runtimes/linux-x64/native",
    "cp target/debug/libstatsig_ffi.so statsig-dotnet/runtimes/linux-x64/native || true",

    "cd statsig-dotnet",
    "dotnet build test/Statsig.Tests.csproj -p:UseLocalProjects=true -r linux-x64",
    "dotnet test test/Statsig.Tests.csproj -p:UseLocalProjects=true",
  ].join(" && "),

  elixir: [
    "cd statsig-elixir",
    "mix deps.get",
    'FORCE_STATSIG_NATIVE_BUILD="true" mix test --timeout 10000 || true',
    'for i in {1..3}; do FORCE_STATSIG_NATIVE_BUILD="true" mix test --failed --timeout 10000 && break; done', // retry any failed tests
  ].join("&& "),

  go: [
    "cargo build -p statsig_ffi",
    "cp target/debug/libstatsig_ffi.so /usr/local/bin/libstatsig_ffi.so || true",
    "cd statsig-go",
    "STATSIG_LIB_PATH=/usr/local/bin/libstatsig_ffi.so go test ./... -v",
  ].join(" && "),

  java: [
    "cargo build -p statsig_ffi",

    "rm -rf statsig-java/src/main/resources/native",

    "mkdir -p statsig-java/src/main/resources/native/x86_64-unknown-linux-gnu",
    "cp target/debug/libstatsig_ffi.so statsig-java/src/main/resources/native/x86_64-unknown-linux-gnu || true",

    "mkdir -p statsig-java/src/main/resources/native/aarch64-apple-darwin",
    "cp target/debug/libstatsig_ffi.dylib statsig-java/src/main/resources/native/aarch64-apple-darwin || true",

    "cd statsig-java",
    "./gradlew test --rerun-tasks --console rich",
  ].join(" && "),

  node: ["cd statsig-node", "pnpm test -- --forceExit"].join(" && "),

  php: [
    "cargo build -p statsig_ffi",
    "cd statsig-php",
    "composer update",
    "composer test",
  ].join(" && "),

  python: [
    'cd statsig-pyo3',
    'python3 -m pytest --capture=no -v --reruns 3',
  ].join(' && '),

  rust: [
    "cargo nextest run -p statsig-rust --features testing --retries=5",
    'cargo nextest run -p statsig-rust --features "with_zstd,testing" --retries=5',
  ].join(" && "),

  cpp: [
    `cargo build -p statsig_ffi --release`,
    "rm -rf statsig-cpp/build && mkdir statsig-cpp/build && cd statsig-cpp/build && cmake -DENABLE_STATSIG_CPP_UNIT_TEST=true -DUSE_LOCAL_BUILD_FILE=true .. && make -b google_tests",
    "ctest --output-on-failure",
  ].join(" && "),
};

type Options = {
  skipDockerBuild: boolean;
  os: OS;
  arch: Arch;
  docker: boolean;
  build: boolean;
  filter: string;
};

export class Test extends CommandBase {
  constructor() {
    super(import.meta.url);

    this.description("Run the tests for all relevant files");

    this.argument("<language>", "The language to run tests for, e.g. python");

    this.option(
      "-sdb, --skip-docker-build",
      "Skip building the docker image",
      false,
    );

    this.option("-n, --no-docker", "Run the tests locally without docker");

    this.option(
      "-os, --os <string>",
      "The OS to run tests for, e.g. debian",
      "debian",
    );

    this.option(
      "-a, --arch <string>",
      "The architecture to run tests for, e.g. amd64",
      "arm64",
    );

    this.option("--no-build", "Skip building the sdk project", true);

    this.option("-f, --filter <string>", "Focus on a specific test", undefined);
  }

  override async run(lang: string, options: Options) {
    Log.title("Running Tests");

    Log.stepBegin("Configuration");
    Log.stepProgress(`Language: ${lang}`);
    Log.stepProgress(`OS: ${options.os}`);
    Log.stepProgress(`Arch: ${options.arch}`);
    Log.stepProgress(`Docker: ${options.docker}`);
    Log.stepProgress(`SDK Build: ${options.build}`);
    Log.stepProgress(`Filter: ${options.filter ?? "Not Specified"}`);
    Log.stepEnd(`Skip Docker Build: ${options.skipDockerBuild}`);

    if (!options.skipDockerBuild && options.docker) {
      buildDockerImage(options.os, options.arch);
    }

    runTests(lang, options);

    Log.conclusion("Tests Ran");
  }
}

function runTests(lang: string, options: Options) {
  const { docker } = getArchInfo(options.arch);
  const dockerImageTag = getDockerImageTag(options.os, options.arch);

  let sdkBuildCommand = BUILD_COMMANDS[lang] ?? "";
  if (!options.build) {
    sdkBuildCommand = "";
  }

  if (sdkBuildCommand.length > 0) {
    sdkBuildCommand = `${sdkBuildCommand} &&`;
  }

  const defaultFilter = DEFAULT_FILTER[lang] ?? "";

  const command =
    sdkBuildCommand +
    TEST_COMMANDS[lang] +
    " " +
    (options.filter ?? defaultFilter);

  Log.title(`Running tests for ${lang}`);
  process.env.STATSIG_RUNNING_TESTS = "1";
  const env = { ...process.env, RUST_BACKTRACE: "1", FORCE_COLOR: "true" };

  if (isLinux(options.os) && options.docker) {
    // The test image's entrypoint is `sh -c`, so the last argument runs inside the container.
    // `-e test_api_key` copies the key from the environment, keeping it off the logged command line.
    const dockerArgs = [
      "run",
      "--rm",
      "--platform",
      docker,
      "-v",
      `${BASE_DIR}:/app`,
      "-v",
      "/tmp:/tmp",
      "-v",
      "/tmp/statsig-server-core/cargo-registry:/usr/local/cargo/registry",
      "-e",
      "RUST_BACKTRACE=1",
      "-e",
      "FORCE_COLOR=true",
      "-e",
      "STATSIG_RUNNING_TESTS=1",
      "-e",
      "test_api_key",
      dockerImageTag,
      `cd /app && ${command}`, // && while true; do sleep 1000; done
    ];
    Log.stepBegin(`Executing docker command for ${lang}`);
    Log.stepProgress(`docker ${dockerArgs.join(" ")}`);
    execFileSync("docker", dockerArgs, { cwd: BASE_DIR, stdio: "inherit", env });
    return;
  }

  Log.stepBegin(`Executing command for ${lang}`);
  Log.stepProgress(`${command}`);

  execSync(command, { cwd: BASE_DIR, stdio: "inherit", env });
}
