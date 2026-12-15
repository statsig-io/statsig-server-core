package com.statsig;

import com.statsig.internal.NativeBinaryResolver;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;

class StatsigJNI {
  private static final boolean LIBRARY_LOADED;
  private static final String TAG = "StatsigJNI";

  static boolean isLibraryLoaded() {
    return LIBRARY_LOADED;
  }

  static {
    // Any throwable escaping this block becomes ExceptionInInitializerError and permanently
    // poisons StatsigJNI, killing all SDK initialization for the JVM's lifetime.
    boolean loaded = false;
    try {
      OutputLogger.logInfo(
          TAG,
          "Detected OS: "
              + NativeBinaryResolver.osName
              + " Arch: "
              + NativeBinaryResolver.normalizedArch);

      loaded = NativeBinaryResolver.load();
    } catch (Throwable t) {
      try {
        OutputLogger.logError(TAG, "Unexpected error during native library initialization: " + t);
      } catch (Throwable ignored) {
        // even logging failed; nothing safe left to do
      }
    }
    LIBRARY_LOADED = loaded;
  }

  // ------------------------------------------------------------------------------------------------------- [Statsig]

  static native long statsigCreateWithExposureAdapter(
      String sdkKey, long optionsRef, ExposureAdapter adapter);

  public static native long statsigCreate(String sdkKey, long optionsRef);

  public static native void statsigRelease(long statsigRef);

  public static native void updateStatsigMetadata(String metadata);

  public native void statsigInitialize(long statsigRef, Runnable callback);

  public native void statsigInitializeWithDetails(
      long statsigRef, CompletableFuture<String> future);

  public native void statsigShutdown(long statsigRef, Runnable callback);

  // -----------------------------------------------------------------------------------------
  // [Statsig: Feature Gate]

  public native boolean statsigCheckGate(
      long statsigRef, long userRef, String gateName, CheckGateOptions options);

  public native String statsigGetFeatureGate(
      long statsigRef, long userRef, String gateName, CheckGateOptions options);

  public native String statsigGetFieldsNeededForGate(long statsigRef, String gateName);

  public native void statsigLogGateExposure(long statsigRef, long userRef, String gateName);

  public native String statsigGetFeatureGateList(long statsigRef);

  // -------------------------------------------------------------------------------------------
  // [Statsig: Experiment]

  public native String statsigGetExperiment(
      long statsigRef, long userRef, String experimentName, GetExperimentOptions options);

  public native void statsigLogExperimentExposure(
      long statsigRef, long userRef, String experimentName);

  public native String statsigGetFieldsNeededForExperiment(long statsigRef, String experimentName);

  public native String statsigGetExperimentList(long statsigRef);

  public native String statsigGetAutotuneList(long statsigRef);

  public native String statsigGetExperimentGroups(long statsigRef, String experimentName);

  // ----------------------------------------------------------------------------------------
  // [Statsig: DynamicConfig]

  public native String statsigGetDynamicConfig(
      long statsigRef, long userRef, String configName, GetDynamicConfigOptions options);

  public native void statsigLogDynamicConfigExposure(
      long statsigRef, long userRef, String configName);

  public native String statsigGetFieldsNeededForDynamicConfig(long statsigRef, String configName);

  public native String statsigGetDynamicConfigList(long statsigRef);

  public native String statsigGetExperimentByGroupName(
      long statsigRef, String experimentName, String groupName);

  public native String statsigGetExperimentByGroupIdAdvanced(
      long statsigRef, String experimentName, String groupId);

  // ------------------------------------------------------------------------------------------------ [Statsig: Layer]

  public native String statsigGetLayer(
      long statsigRef, long userRef, String layerName, GetLayerOptions options);

  public native void statsigManuallyLogLayerParamExposure(
      long statsigRef, long userRef, String layerName, String param);

  public native String statsigGetFieldsNeededForLayer(long statsigRef, String layerName);

  public native void statsigLogLayerParamExposure(long statsigRef, String layerJson, String param);

  // ----------------------------------------------------------------------------------------
  // [Statsig: Event Logging]

  public native void statsigLogEvent(
      long statsigRef, long userRef, String eventName, String value, Map<String, String> metadata);

  public static native void statsigLogEventWithLong(
      long statsigRef, long userRef, String eventName, long value, Map<String, String> metadata);

  public native void statsigLogEventWithDouble(
      long statsigRef, long userRef, String eventName, double value, Map<String, String> metadata);

  public native void statsigFlushEvents(long statsigRef, Runnable callback);

  // ------------------------------------------------------------------------------------------
  // [Statsig: Param Store]

  public native String statsigGetParameterStore(long statsigRef, String parameterStoreName);

  public native String statsigGetParameterStoreList(long statsigRef);

  public native String statsigGetLayerList(long statsigRef);

  public native String statsigGetParameterNamesFromParameterStore(
      long statsigRef, long userRef, String parameterStoreName);

  public native String statsigGetParameterTypesFromParameterStore(
      long statsigRef, long userRef, String parameterStoreName);

  public native String statsigGetStringParameterFromParameterStore(
      long statsigRef,
      long userRef,
      String parameterStoreName,
      String parameterName,
      String defaultValue);

  public native boolean statsigGetBooleanParameterFromParameterStore(
      long statsigRef,
      long userRef,
      String parameterStoreName,
      String parameterName,
      boolean defaultValue);

  public native double statsigGetFloatParameterFromParameterStore(
      long statsigRef,
      long userRef,
      String parameterStoreName,
      String parameterName,
      double defaultValue);

  public native long statsigGetIntegerParameterFromParameterStore(
      long statsigRef,
      long userRef,
      String parameterStoreName,
      String parameterName,
      long defaultValue);

  public native String statsigGetObjectParameterFromParameterStore(
      long statsigRef,
      long userRef,
      String parameterStoreName,
      String parameterName,
      String defaultValue);

  public native String statsigGetArrayParameterFromParameterStore(
      long statsigRef,
      long userRef,
      String parameterStoreName,
      String parameterName,
      String defaultValue);

  // --------------------------------------------------------------------------------------
  // [Statsig: Local Overrides]

  public native void statsigOverrideGate(
      long statsigRef, String gateName, String userId, boolean overrideVal);

  public native void statsigOverrideDynamicConfig(
      long statsigRef, String configName, String userId, Map<String, Object> overrideVal);

  public native void statsigOverrideLayer(
      long statsigRef, String layerName, String userId, Map<String, Object> overrideVal);

  public native void statsigOverrideExperiment(
      long statsigRef, String experimentName, String userId, Map<String, Object> overrideVal);

  public native void statsigOverrideExperimentByGroupName(
      long statsigRef, String experimentName, String userId, String groupName);

  public native void statsigOverrideParameterStore(
      long statsigRef, String parameterStoreName, String userId, Map<String, Object> overrideVal);

  public native void statsigRemoveGateOverride(long statsigRef, String gateName, String userId);

  public native void statsigRemoveDynamicConfigOverride(
      long statsigRef, String configName, String userId);

  public native void statsigRemoveExperimentOverride(
      long statsigRef, String experimentName, String userId);

  public native void statsigRemoveLayerOverride(long statsigRef, String layerName, String userId);

  public native void statsigRemoveParameterStoreOverride(
      long statsigRef, String parameterStoreName, String userId);

  public native void statsigRemoveAllOverrides(long statsigRef);

  // ------------------------------------------------------------------------------------------------- [Statsig: Misc]

  public native String statsigGetClientInitResponse(
      long statsigRef, long userRef, ClientInitResponseOptions options);

  public native String statsigGetCMABRankedVariants(long statsigRef, long userRef, String cmabName);

  public native void statsigLogCMABExposure(
      long statsigRef, long userRef, String cmabName, String ruleId);

  public native void statsigIdentify(long statsigRef, long userRef);

  // --------------------------------------------------------------------------------------------------- [StatsigUser]

  // [S2SDK-165] Takes the binary payload produced by StatsigUserPayload.encode
  // (decoded by user_payload.rs). Previously ten string arguments with
  // JSON-serialized maps; the binary form avoids the JSON serialize/parse round
  // trip and per-string UTF-16 -> UTF-8 conversions on the construction hot path.
  // Deliberately NOT named statsigUserCreate: JNI symbols for non-overloaded
  // methods don't encode the signature, so a stale native lib would bind the old
  // ten-string entry point with the wrong ABI and crash the JVM; the new name
  // makes a jar/native mismatch fail fast with UnsatisfiedLinkError instead.
  public static native long statsigUserCreateFromPayload(byte[] payload);

  public static native void statsigUserRelease(long userRef);

  public static native long statsigFpEnrichmentProviderCreate(
      String sdkKey, String url, long timeoutMs, long retries, ProxyConfig proxyConfig);

  public static native void statsigFpEnrichmentProviderRelease(long providerRef);

  public static native String statsigFpUserBuilderBuildBlocking(long providerRef, String jsonData);

  public static native boolean statsigFpUserBuilderBuildAsync(
      long providerRef, String jsonData, java.util.function.Consumer<String> callback);

  // ------------------------------------------------------------------------------------------------ [StatsigOptions]

  /**
   * StatsigOptions
   *
   * <p>WARNING: The order of parameters in this method **MUST MATCH EXACTLY** with the
   * corresponding Rust implementation in `statsig_options_jni.rs`. Any mismatch will cause
   * incorrect values to be passed across the JNI boundary.
   */
  public static native long statsigOptionsCreate(
      String specsUrl,
      String logEventUrl,
      String idListsUrl,
      long idListsSyncIntervalMs,
      long specsSyncIntervalMs,
      long eventLoggingFlushIntervalMs,
      long eventLoggingMaxQueueSize,
      long eventLoggingMaxPendingBatchQueueSize,
      long exposureDedupeMaxKeys,
      long initTimeoutMs,
      String environment,
      long outputLoggerLevel,
      String serviceName,
      PersistentStorage persistentStorage,
      ObservabilityClient observabilityClient,
      DataStore dataStore,
      OutputLoggerProvider outputLoggerProvider,
      ProxyConfig proxyConfig,
      List<SpecAdapterConfig> specAdapterConfigs,
      boolean enableIDLists,
      boolean enableDcsDeltas,
      boolean waitForCountryLookupInit,
      boolean disableAllLogging,
      boolean waitForUserAgentInit,
      boolean disableNetwork,
      boolean disableUserCountry,
      boolean fallbackToStatsigApi,
      boolean useThirdPartyUAParser,
      long idListsRequestTimeoutMs);

  public static native void statsigOptionsRelease(long optionsRef);
}
