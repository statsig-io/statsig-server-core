package com.statsig.internal;

import com.statsig.OutputLogger;
import com.statsig.Statsig;
import java.io.*;
import java.net.URL;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.Properties;

public class NativeBinaryResolver {
  static final String TAG = "NativeBinaryResolver";
  static final String STATSIG_SKIP_MUSL_DETECTION = "STATSIG_SKIP_MUSL_DETECTION";
  static final String STATSIG_SKIP_MUSL_DETECTION_PROPERTY = "statsig.skip.musl.detection";
  static String sdkVersion;

  public static String osName = System.getProperty("os.name").toLowerCase();
  public static String normalizedArch = normalizeArch();

  static {
    try {
      InputStream input =
          Statsig.class.getClassLoader().getResourceAsStream("statsigsdk.properties");
      Properties props = new Properties();
      props.load(input);
      sdkVersion = props.getProperty("version");
    } catch (Exception e) {
      // e.g. NPE when statsigsdk.properties is stripped from a shaded jar.
      preserveInterrupt(e);
      sdkVersion = "unknown";
    }
  }

  /**
   * The broad catches in this class swallow anything the loader throws so class initialization
   * can't be aborted. An interrupt arriving as InterruptedException — or as InterruptedIOException
   * from blocking I/O — would have its flag cleared on the way through, so restore it for the
   * caller.
   */
  static void preserveInterrupt(Throwable t) {
    if (t instanceof InterruptedException || t instanceof InterruptedIOException) {
      Thread.currentThread().interrupt();
    }
  }

  /** [Internal] Library Loading */
  public static boolean load() {
    // Runs from StatsigJNI's static initializer: any escaping throwable becomes
    // ExceptionInInitializerError and permanently poisons the class.
    try {
      boolean loaded =
          tryLoadFromSystemPropertyOrEnv()
              || tryLoadFromLibraryPath()
              || loadNativeLibraryFromResources();

      if (!loaded) {
        logNativeLibraryError();
      }

      return loaded;
    } catch (Throwable t) {
      preserveInterrupt(t);
      OutputLogger.logError(TAG, "Unexpected error while loading native library: " + t);
      return false;
    }
  }

  private static boolean loadNativeLibraryFromResources() {
    String osName = NativeBinaryResolver.osName;
    String arch = NativeBinaryResolver.normalizedArch;
    try {
      URL resource = findLibraryResource(Statsig.class.getClassLoader());

      if (resource == null) {
        OutputLogger.logError(
            TAG, "Unable to find native library resource for OS: " + osName + " Arch: " + arch);
        return false;
      }

      OutputLogger.logInfo(TAG, "Loading native library: " + resource);
      String libPath = writeLibToTempFile(resource);

      if (libPath == null) {
        return false;
      }

      OutputLogger.logInfo(TAG, "Loaded native library: " + libPath);
      System.load(libPath);

      return true;
    } catch (UnsatisfiedLinkError e) {
      OutputLogger.logError(
          TAG,
          String.format(
              "Error: Failed to load native library for the specific OS and architecture. "
                  + "Operating System: %s, Architecture: %s. "
                  + "Please ensure that the necessary dependencies have been added to your project configuration.\n",
              osName, arch));
      OutputLogger.logError(TAG, e.getMessage());
      return false;
    }
  }

  private static boolean tryLoadFromSystemPropertyOrEnv() {
    String overridePath = System.getProperty("statsig.native.lib");
    if (overridePath == null || overridePath.isEmpty()) {
      overridePath = System.getenv("STATSIG_NATIVE_LIB");
    }

    if (overridePath == null || overridePath.isEmpty()) {
      return false;
    }

    try {
      OutputLogger.logInfo(TAG, "Loading native library from override path: " + overridePath);
      System.load(overridePath);
      return true;
    } catch (UnsatisfiedLinkError | SecurityException e) {
      OutputLogger.logError(TAG, "Failed to load native lib from override path: " + e.getMessage());
      return false;
    }
  }

  public static boolean tryLoadFromLibraryPath() {
    try {
      OutputLogger.logInfo(TAG, "Attempting to load native library from java.library.path");
      System.loadLibrary("statsig_ffi");
      return true;
    } catch (UnsatisfiedLinkError e) {
      return false;
    }
  }

  static URL findLibraryResource(ClassLoader cl) {
    URL resource = null;

    String platform = genDetectedPlatform();
    String libName = getLibFileName();

    if (platform != null && libName != null) {
      String resourcePath = "native/" + platform + "/" + libName;
      resource = cl.getResource(resourcePath);
      // Keep custom resource paths first. A 32-bit Windows JVM typically reports
      // x86, while the published classifier uses Rust's i686 target name.
      if (resource == null && osName.startsWith("windows") && isWindowsX86Alias(normalizedArch)) {
        resource = cl.getResource("native/i686-pc-windows-msvc/" + libName);
      }
    }

    return resource;
  }

  private static String writeLibToTempFile(URL resource) {
    try (InputStream in = resource.openStream()) {
      if (in == null) {
        OutputLogger.logError(TAG, "Unable to open stream for resource: " + resource);
        return null;
      }

      File temp = File.createTempFile("statsig_java_lib", null);
      temp.deleteOnExit();

      try (OutputStream out = new FileOutputStream(temp)) {
        byte[] buffer = new byte[1024];
        int length;
        while ((length = in.read(buffer)) != -1) {
          out.write(buffer, 0, length);
        }
      }

      OutputLogger.logInfo(
          TAG,
          "Successfully created a temporary file for the native library at: "
              + temp.getAbsolutePath());
      return temp.getAbsolutePath();
    } catch (IOException e) {
      preserveInterrupt(e);
      OutputLogger.logError(
          TAG, "I/O Error while writing the library to a temporary file: " + e.getMessage());
      return null;
    }
  }

  private static void logNativeLibraryError() {
    String osName = NativeBinaryResolver.osName;
    String arch = NativeBinaryResolver.normalizedArch;
    StringBuilder message =
        new StringBuilder("Ensure the correct native library is available for your platform.\n");
    String normalizedOsName = osName.toLowerCase().replace(" ", "");

    if (normalizedOsName.contains("macos")) {
      addDepStringToError(message, "macOS", arch, "apple-darwin");
    } else if (normalizedOsName.contains("linux")) {
      String dependencyName = isMusl() ? "unknown-linux-musl" : "unknown-linux-gnu";
      addDepStringToError(message, "Linux", arch, dependencyName);
    } else if (normalizedOsName.contains("win")) {
      addDepStringToError(
          message, "Windows", isWindowsX86Alias(arch) ? "i686" : arch, "pc-windows-msvc");
    } else {
      message.append(String.format("Unsupported OS: %s. Check your environment.\n", osName));
    }

    message.append("For further assistance, refer to the documentation or contact support.");
    OutputLogger.logError(TAG, message.toString());
  }

  private static void addDepStringToError(
      StringBuilder message, String os, String arch, String platform) {
    message.append(
        String.format(
            "For %s with %s architecture, add the following to build.gradle:\n", os, arch));
    message.append(
        String.format("  implementation 'com.statsig:javacore:<version>:%s-%s'\n", arch, platform));
  }

  private static String getLibFileName() {
    if (osName.contains("win")) {
      return "statsig_ffi.dll";
    } else if (osName.contains("mac")) {
      return "libstatsig_ffi.dylib";
    } else if (osName.contains("linux")) {
      return "libstatsig_ffi.so";
    }
    return null;
  }

  private static String genDetectedPlatform() {
    if (osName.contains("win")) {
      return normalizedArch + "-pc-windows-msvc";
    }

    if (osName.contains("mac")) {
      return normalizedArch + "-apple-darwin";
    }

    if (osName.contains("linux")) {
      if (isMusl()) {
        return normalizedArch + "-unknown-linux-musl";
      }

      return normalizedArch + "-unknown-linux-gnu";
    }
    return null;
  }

  private static boolean isWindowsX86Alias(String arch) {
    return "x86".equals(arch) || "ia32".equals(arch) || arch.matches("i[345]86");
  }

  private static String normalizeArch() {
    String cpuArch = System.getProperty("os.arch").toLowerCase();
    if (cpuArch.contains("aarch64") || cpuArch.contains("arm64")) {
      return "aarch64";
    } else if (cpuArch.contains("x86_64") || cpuArch.contains("amd64")) {
      return "x86_64";
    } else if (cpuArch.contains("i686")) {
      return "i686";
    } else {
      return cpuArch;
    }
  }

  private static boolean isMusl() {
    Boolean shouldSkipDetection = readShouldSkipMuslDetection();
    if (shouldSkipDetection != null && shouldSkipDetection) {
      return false;
    }

    boolean musl = isMuslFromFilesystem();
    if (!musl) {
      musl = isMuslFromChildProcess();
    }

    return musl;
  }

  private static boolean isMuslFromFilesystem() {
    try {
      String output = new String(Files.readAllBytes(Paths.get("/usr/bin/ldd")));
      return output.contains("musl");
    } catch (IOException e) {
      preserveInterrupt(e);
      return false;
    } catch (Throwable t) {
      preserveInterrupt(t);
      OutputLogger.logWarning(
          TAG,
          "Unexpected error reading /usr/bin/ldd for musl detection: "
              + t
              + ". Assuming glibc (non-musl).");
      return false;
    }
  }

  private static boolean isMuslFromChildProcess() {
    try {
      Process process = Runtime.getRuntime().exec("ldd --version");
      BufferedReader reader = new BufferedReader(new InputStreamReader(process.getInputStream()));

      String line;
      while ((line = reader.readLine()) != null) {
        if (line.toLowerCase().contains("musl")) {
          return true;
        }
      }

      return false;
    } catch (IOException e) {
      preserveInterrupt(e);
      return false;
    } catch (Throwable t) {
      // Instrumented runtimes (e.g. security java agents) can throw more than IOException here.
      preserveInterrupt(t);
      OutputLogger.logWarning(
          TAG,
          "Unexpected error running 'ldd --version' for musl detection: "
              + t
              + ". Assuming glibc (non-musl).");
      return false;
    }
  }

  static Boolean readShouldSkipMuslDetection() {
    return resolveSkipMuslDetection(
        System.getProperty(STATSIG_SKIP_MUSL_DETECTION_PROPERTY),
        System.getenv(STATSIG_SKIP_MUSL_DETECTION));
  }

  static Boolean resolveSkipMuslDetection(String propertyValue, String envValue) {
    Boolean fromProperty = parseOverrideOrWarn(propertyValue, STATSIG_SKIP_MUSL_DETECTION_PROPERTY);
    if (fromProperty != null) {
      return fromProperty;
    }

    return parseOverrideOrWarn(envValue, STATSIG_SKIP_MUSL_DETECTION);
  }

  private static Boolean parseOverrideOrWarn(String value, String sourceName) {
    Boolean parsed = parseBooleanOverride(value);
    if (value != null && parsed == null) {
      OutputLogger.logWarning(
          TAG,
          String.format(
              "Invalid value '%s' for %s (skip musl detection). Use true/false/1/0. Ignoring.",
              value, sourceName));
    }

    return parsed;
  }

  static Boolean parseBooleanOverride(String input) {
    if (input == null) {
      return null;
    }

    String normalized = input.trim();
    if (normalized.isEmpty()) {
      return null;
    }

    if (normalized.equalsIgnoreCase("true")) {
      return true;
    }

    if (normalized.equals("1")) {
      return true;
    }

    if (normalized.equalsIgnoreCase("false")) {
      return false;
    }

    if (normalized.equals("0")) {
      return false;
    }

    return null;
  }
}
