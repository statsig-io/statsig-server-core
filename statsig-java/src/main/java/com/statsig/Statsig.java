package com.statsig;

import com.alibaba.fastjson2.JSON;
import com.alibaba.fastjson2.JSONReader;
import com.alibaba.fastjson2.TypeReference;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;

public class Statsig {

  // Shared Instance
  private static volatile Statsig sharedInstance = null;

  public static Statsig shared() {
    if (!hasShared()) {
      System.err.println(
          "[Statsig] No shared instance has been created yet. Call newShared() before using it. Returning an invalid instance");
      return createErrorStatsigInstance();
    }

    return sharedInstance;
  }

  public static boolean hasShared() {
    return sharedInstance != null;
  }

  public static Statsig newShared(String sdkKey, StatsigOptions options) {
    if (hasShared()) {
      System.err.println(
          "[Statsig] Shared instance has been created, call removeShared() if you want to create another one. "
              + "Returning an invalid instance");
      return createErrorStatsigInstance();
    }
    sharedInstance = new Statsig(sdkKey, options);

    return sharedInstance;
  }

  public static Statsig newShared(String sdkKey) {
    if (hasShared()) {
      System.err.println(
          "[Statsig] Shared instance has been created, call removeSharedInstance() if you want to create another one. "
              + "Returning an invalid instance");
      return createErrorStatsigInstance();
    }
    sharedInstance = new Statsig(sdkKey);

    return sharedInstance;
  }

  public static void removeSharedInstance() {
    sharedInstance = null;
  }

  // Java keeps the receiver through argument evaluation, and JNI roots it until return.
  // Register cleanup on that receiver so a last use cannot release the handle early.
  private final StatsigJNI nativeCalls = new StatsigJNI();
  private final long ref;
  private final ScheduledExecutorService scheduler = Executors.newScheduledThreadPool(1);

  private static void registerNativeCleanup(StatsigJNI receiver, long nativeRef) {
    ResourceCleaner.register(
        receiver,
        () -> {
          if (nativeRef != 0) StatsigJNI.statsigRelease(nativeRef);
        });
  }

  /**
   * Instantiates a new Statsig instance that connects to Statsig Service.
   *
   * <p>It is recommended to create a single instance for the entire application's lifecycle. In
   * rare situations where the application requires feature evaluation from different Statsig
   * projects or environments, you may instantiate multiple instances. However, these should be
   * maintained throughout the application's lifecycle, rather than being created for each request
   * or thread.
   *
   * @param sdkKey secret key to connect to Statsig Service
   * @param options a customized instance of StatsigOptions that configures the behavior of the
   *     Statsig instance.
   */
  public Statsig(String sdkKey, StatsigOptions options) {
    if (sdkKey == null) {
      System.err.println("[Statsig] Error: sdkKey cannot be null.");
      sdkKey = "";
    }
    StatsigJNI.updateStatsigMetadata(StatsigMetadata.getSerializedCopy());
    this.ref =
        options.exposureAdapter == null
            ? StatsigJNI.statsigCreate(sdkKey, options.getRef())
            : StatsigJNI.statsigCreateWithExposureAdapter(
                sdkKey, options.getRef(), options.exposureAdapter);

    registerNativeCleanup(nativeCalls, ref);
  }

  /**
   * Instantiates a new Statsig instance that connects to Statsig Service with default options.
   *
   * @param sdkKey secret key to connect to Statsig Service
   */
  public Statsig(String sdkKey) {
    if (sdkKey == null) {
      System.err.println("[Statsig] Error: sdkKey cannot be null.");
      sdkKey = "";
    }
    StatsigJNI.updateStatsigMetadata(StatsigMetadata.getSerializedCopy());
    this.ref = StatsigJNI.statsigCreate(sdkKey, 0);

    registerNativeCleanup(nativeCalls, ref);
  }

  /** Returns a borrowed native handle. The caller must retain this SDK while using it. */
  public long getRef() {
    return ref;
  }

  public CompletableFuture<Void> initialize() {
    CompletableFuture<Void> future = new CompletableFuture<>();
    Runnable callback =
        () -> {
          // Complete the future when the native operation is done
          future.complete(null);
        };

    nativeCalls.statsigInitialize(ref, callback);
    return future;
  }

  /**
   * Drains queued events and releases SDK resources. Await the returned future before exiting.
   * Garbage collection releases native references without flushing pending events.
   *
   * @return a future that completes when shutdown finishes
   */
  public CompletableFuture<Void> shutdown() {
    CompletableFuture<Void> future = new CompletableFuture<>();
    Runnable callback =
        () -> {
          // Complete the future when the native operation is done
          future.complete(null);
        };

    nativeCalls.statsigShutdown(ref, callback);
    return future;
  }

  // -------------------------
  // ----- Feature Gate ------
  // -------------------------
  public boolean checkGate(StatsigUser user, String gateName) {
    return nativeCalls.statsigCheckGate(ref, user.getRef(), gateName, null);
  }

  public boolean checkGate(StatsigUser user, String gateName, CheckGateOptions options) {
    return nativeCalls.statsigCheckGate(ref, user.getRef(), gateName, options);
  }

  public void manuallyLogGateExposure(StatsigUser user, String gateName) {
    nativeCalls.statsigLogGateExposure(ref, user.getRef(), gateName);
  }

  public String[] getFieldsNeededForGate(String gateName) {
    String resultJSON = nativeCalls.statsigGetFieldsNeededForGate(ref, gateName);
    return JSON.parseObject(resultJSON, String[].class);
  }

  public List<String> getFeatureGateList() {
    String resultJSON = nativeCalls.statsigGetFeatureGateList(ref);
    if (resultJSON == null || resultJSON.isEmpty()) {
      return new ArrayList<>();
    }
    return JSON.parseArray(resultJSON, String.class);
  }

  public FeatureGate getFeatureGate(StatsigUser user, String gateName) {
    String gateJson = nativeCalls.statsigGetFeatureGate(ref, user.getRef(), gateName, null);
    FeatureGate gate = JSON.parseObject(gateJson, FeatureGate.class);
    if (gate != null) {
      gate.setRawJson(gateJson);
    }
    return gate;
  }

  public FeatureGate getFeatureGate(StatsigUser user, String gateName, CheckGateOptions options) {
    String gateJson = nativeCalls.statsigGetFeatureGate(ref, user.getRef(), gateName, options);
    FeatureGate gate = JSON.parseObject(gateJson, FeatureGate.class);
    if (gate != null) {
      gate.setRawJson(gateJson);
    }
    return gate;
  }

  // -------------------------
  // ----- Get Experiment ----
  // -------------------------
  public Experiment getExperiment(StatsigUser user, String experimentName) {
    String experJson = nativeCalls.statsigGetExperiment(ref, user.getRef(), experimentName, null);
    Experiment experiment = Experiment.fromJson(experJson);
    if (experiment != null) {
      experiment.setRawJson(experJson);
    }
    return experiment;
  }

  public Experiment getExperiment(
      StatsigUser user, String experimentName, GetExperimentOptions options) {
    String experJson =
        nativeCalls.statsigGetExperiment(ref, user.getRef(), experimentName, options);
    Experiment experiment = Experiment.fromJson(experJson);
    if (experiment != null) {
      experiment.setRawJson(experJson);
    }
    return experiment;
  }

  public void manuallyLogExperimentExposure(StatsigUser user, String experimentName) {
    nativeCalls.statsigLogExperimentExposure(ref, user.getRef(), experimentName);
  }

  public String[] getFieldsNeededForExperiment(String experimentName) {
    String resultJSON = nativeCalls.statsigGetFieldsNeededForExperiment(ref, experimentName);
    return JSON.parseObject(resultJSON, String[].class);
  }

  public List<String> getExperimentList() {
    String resultJSON = nativeCalls.statsigGetExperimentList(ref);
    if (resultJSON == null || resultJSON.isEmpty()) {
      return new ArrayList<>();
    }
    return JSON.parseArray(resultJSON, String.class);
  }

  public List<String> getAutotuneList() {
    String resultJSON = nativeCalls.statsigGetAutotuneList(ref);
    if (resultJSON == null || resultJSON.isEmpty()) {
      return new ArrayList<>();
    }
    return JSON.parseArray(resultJSON, String.class);
  }

  /**
   * Returns the experiment's active state and the group name, rule id, id type, and return value
   * for each of its groups, without requiring a user evaluation.
   *
   * <p>{@code isExperimentActive} is null if the name does not refer to an experiment (unknown name
   * or a non-experiment entity like a dynamic config or autotune); otherwise it reflects the
   * experiment's isActive state, and {@code groups} contains the experiment's groups regardless of
   * that state. Rules that are not experiment groups (e.g. holdout or sizing rules) are excluded.
   *
   * @param experimentName the name of the experiment
   * @return the experiment's active state and its groups
   */
  public ExperimentGroupsResult getExperimentGroups(String experimentName) {
    String resultJSON = nativeCalls.statsigGetExperimentGroups(ref, experimentName);
    if (resultJSON == null || resultJSON.isEmpty()) {
      return new ExperimentGroupsResult(null, new ArrayList<>());
    }
    return JSON.parseObject(resultJSON, ExperimentGroupsResult.class);
  }

  public Experiment getExperimentByGroupName(String experimentName, String groupName) {
    String experJson = nativeCalls.statsigGetExperimentByGroupName(ref, experimentName, groupName);
    Experiment experiment = Experiment.fromJson(experJson);
    if (experiment != null) {
      experiment.setRawJson(experJson);
    }
    return experiment;
  }

  public Experiment getExperimentByGroupIdAdvanced(String experimentName, String groupId) {
    String experJson =
        nativeCalls.statsigGetExperimentByGroupIdAdvanced(ref, experimentName, groupId);
    Experiment experiment = Experiment.fromJson(experJson);
    if (experiment != null) {
      experiment.setRawJson(experJson);
    }
    return experiment;
  }

  // -------------------------
  // - Get Dynamic Config ----
  // -------------------------

  public DynamicConfig getDynamicConfig(StatsigUser user, String configName) {
    String configJson = nativeCalls.statsigGetDynamicConfig(ref, user.getRef(), configName, null);
    DynamicConfig config = JSON.parseObject(configJson, DynamicConfig.class);
    if (config != null) {
      config.setRawJson(configJson);
    }
    return config;
  }

  public DynamicConfig getDynamicConfig(
      StatsigUser user, String configName, GetDynamicConfigOptions options) {
    String configJson =
        nativeCalls.statsigGetDynamicConfig(ref, user.getRef(), configName, options);
    DynamicConfig config = JSON.parseObject(configJson, DynamicConfig.class);
    if (config != null) {
      config.setRawJson(configJson);
    }
    return config;
  }

  public void manuallyLogDynamicConfigExposure(StatsigUser user, String configName) {
    nativeCalls.statsigLogDynamicConfigExposure(ref, user.getRef(), configName);
  }

  public String[] getFieldsNeededForDynamicConfig(String configName) {
    String resultJSON = nativeCalls.statsigGetFieldsNeededForDynamicConfig(ref, configName);
    return JSON.parseObject(resultJSON, String[].class);
  }

  public List<String> getDynamicConfigList() {
    String resultJSON = nativeCalls.statsigGetDynamicConfigList(ref);
    if (resultJSON == null || resultJSON.isEmpty()) {
      return new ArrayList<>();
    }
    return JSON.parseArray(resultJSON, String.class);
  }

  // -------------------------
  // ----- Get Layer ---------
  // -------------------------

  public Layer getLayer(StatsigUser user, String layerName) {
    String layerJson = nativeCalls.statsigGetLayer(ref, user.getRef(), layerName, null);
    Layer layer = JSON.parseObject(layerJson, Layer.class);
    if (layer != null) {
      // Set the Statsig reference in the Layer instance
      layer.setRawJson(layerJson);
      layer.setStatsigInstance(this);
    }
    return layer;
  }

  public Layer getLayer(StatsigUser user, String layerName, GetLayerOptions options) {
    String layerJson = nativeCalls.statsigGetLayer(ref, user.getRef(), layerName, options);
    Layer layer = JSON.parseObject(layerJson, Layer.class);
    if (layer != null) {
      // Set the Statsig reference in the Layer instance
      layer.setRawJson(layerJson);
      layer.setStatsigInstance(this);
      layer.setDisableExposureLogging(options != null && options.disableExposureLogging);
    }
    return layer;
  }

  public void manuallyLogLayerParamExposure(StatsigUser user, String layerName, String param) {
    nativeCalls.statsigManuallyLogLayerParamExposure(ref, user.getRef(), layerName, param);
  }

  public String[] getFieldsNeededForLayer(String layerName) {
    String resultJSON = nativeCalls.statsigGetFieldsNeededForLayer(ref, layerName);
    return JSON.parseObject(resultJSON, String[].class);
  }

  public CompletableFuture<InitializeDetails> initializeWithDetails() {
    CompletableFuture<String> future = new CompletableFuture<>();

    nativeCalls.statsigInitializeWithDetails(ref, future);

    return future.thenApply(json -> JSON.parseObject(json, InitializeDetails.class));
  }

  public CMABRankedVariant[] getCMABRankedVariants(StatsigUser user, String cmabName) {
    String cmabJson = nativeCalls.statsigGetCMABRankedVariants(ref, user.getRef(), cmabName);
    CMABRankedVariant[] result = JSON.parseObject(cmabJson, CMABRankedVariant[].class);

    return result != null ? result : new CMABRankedVariant[0];
  }

  public void logCMABExposure(StatsigUser user, String cmabName, String ruleId) {
    nativeCalls.statsigLogCMABExposure(ref, user.getRef(), cmabName, ruleId);
  }

  // -------------------------
  // -- Get Parameter Store --
  // -------------------------

  public ParameterStore getParameterStore(StatsigUser user, String parameterStoreName) {
    String storeJson = nativeCalls.statsigGetParameterStore(ref, parameterStoreName);
    ParameterStore store = JSON.parseObject(storeJson, ParameterStore.class);
    if (store != null) {
      // Set the Statsig reference in the Layer instance
      store.setStatsigInstance(this);
      store.setUser(user);
    }
    return store;
  }

  public List<String> getParameterStoreList() {
    String resultJSON = nativeCalls.statsigGetParameterStoreList(ref);
    if (resultJSON == null || resultJSON.isEmpty()) {
      return new ArrayList<>();
    }
    return JSON.parseArray(resultJSON, String.class);
  }

  public List<String> getLayerList() {
    String resultJSON = nativeCalls.statsigGetLayerList(ref);
    if (resultJSON == null || resultJSON.isEmpty()) {
      return new ArrayList<>();
    }
    return JSON.parseArray(resultJSON, String.class);
  }

  public List<String> getParameterNamesFromParameterStore(
      StatsigUser user, String parameterStoreName) {
    String resultJSON =
        nativeCalls.statsigGetParameterNamesFromParameterStore(
            ref, user.getRef(), parameterStoreName);
    if (resultJSON == null || resultJSON.isEmpty()) {
      return new ArrayList<>();
    }
    try {
      List<String> parameterNames = JSON.parseArray(resultJSON, String.class);
      return parameterNames != null ? parameterNames : new ArrayList<>();
    } catch (Exception e) {
      return new ArrayList<>();
    }
  }

  public Map<String, String> getParameterTypesFromParameterStore(
      StatsigUser user, String parameterStoreName) {
    String resultJSON =
        nativeCalls.statsigGetParameterTypesFromParameterStore(
            ref, user.getRef(), parameterStoreName);
    if (resultJSON == null || resultJSON.isEmpty()) {
      return new LinkedHashMap<>();
    }
    try {
      LinkedHashMap<String, String> parameterTypes =
          JSON.parseObject(resultJSON, new TypeReference<LinkedHashMap<String, String>>() {});
      return parameterTypes != null ? parameterTypes : new LinkedHashMap<>();
    } catch (Exception e) {
      return new LinkedHashMap<>();
    }
  }

  public String getStringFromParameterStore(
      StatsigUser user, String parameterStoreName, String parameterName, String defaultValue) {
    return nativeCalls.statsigGetStringParameterFromParameterStore(
        ref, user.getRef(), parameterStoreName, parameterName, defaultValue);
  }

  public boolean getBooleanFromParameterStore(
      StatsigUser user, String parameterStoreName, String parameterName, boolean defaultValue) {
    return nativeCalls.statsigGetBooleanParameterFromParameterStore(
        ref, user.getRef(), parameterStoreName, parameterName, defaultValue);
  }

  public double getDoubleFromParameterStore(
      StatsigUser user, String parameterStoreName, String parameterName, double defaultValue) {
    return nativeCalls.statsigGetFloatParameterFromParameterStore(
        ref, user.getRef(), parameterStoreName, parameterName, defaultValue);
  }

  public long getLongFromParameterStore(
      StatsigUser user, String parameterStoreName, String parameterName, long defaultValue) {
    return nativeCalls.statsigGetIntegerParameterFromParameterStore(
        ref, user.getRef(), parameterStoreName, parameterName, defaultValue);
  }

  public int getIntFromParameterStore(
      StatsigUser user, String parameterStoreName, String parameterName, int defaultValue) {
    return (int)
        nativeCalls.statsigGetIntegerParameterFromParameterStore(
            ref, user.getRef(), parameterStoreName, parameterName, defaultValue);
  }

  public Map<String, Object> getMapFromParameterStore(
      StatsigUser user,
      String parameterStoreName,
      String parameterName,
      Map<String, Object> defaultValue) {
    String defaultValueJSON = JSON.toJSONString(defaultValue);

    String result =
        nativeCalls.statsigGetObjectParameterFromParameterStore(
            ref, user.getRef(), parameterStoreName, parameterName, defaultValueJSON);

    if (result == null) {
      return defaultValue;
    }

    Map<String, Object> map =
        JSON.parseObject(
            result,
            new TypeReference<Map<String, Object>>() {},
            JSONReader.Feature.UseNativeObject);
    return map != null ? map : defaultValue;
  }

  public Object[] getArrayFromParameterStore(
      StatsigUser user, String parameterStoreName, String parameterName, Object[] defaultValue) {
    String defaultValueJSON = JSON.toJSONString(defaultValue);

    String result =
        nativeCalls.statsigGetArrayParameterFromParameterStore(
            ref, user.getRef(), parameterStoreName, parameterName, defaultValueJSON);

    Object[] array = JSON.parseObject(result, Object[].class);
    return array != null ? array : defaultValue;
  }

  public void logEvent(StatsigUser user, String eventName) {
    nativeCalls.statsigLogEvent(ref, user.getRef(), eventName, null, null);
  }

  public void logEvent(
      StatsigUser user, String eventName, String value, Map<String, String> metadata) {
    nativeCalls.statsigLogEvent(ref, user.getRef(), eventName, value, metadata);
  }

  public void logEvent(StatsigUser user, String eventName, String value) {
    nativeCalls.statsigLogEvent(ref, user.getRef(), eventName, value, null);
  }

  public void logEvent(
      StatsigUser user, String eventName, double value, Map<String, String> metadata) {
    nativeCalls.statsigLogEventWithDouble(ref, user.getRef(), eventName, value, metadata);
  }

  public void logEvent(StatsigUser user, String eventName, double value) {
    nativeCalls.statsigLogEventWithDouble(ref, user.getRef(), eventName, value, null);
  }

  public CompletableFuture<Void> flushEvents() {
    CompletableFuture<Void> future = new CompletableFuture<>();
    Runnable callback =
        () -> {
          future.complete(null);
        };

    nativeCalls.statsigFlushEvents(ref, callback);
    return future;
  }

  public String getClientInitializeResponse(StatsigUser user) {
    // if no gcir option passed in, will default to djb2
    return nativeCalls.statsigGetClientInitResponse(ref, user.getRef(), null);
  }

  public String getClientInitializeResponse(StatsigUser user, ClientInitResponseOptions options) {
    return nativeCalls.statsigGetClientInitResponse(ref, user.getRef(), options);
  }

  /**
   * Overrides a gate with the specified value.
   *
   * @param gateName The name of the gate to override
   * @param gateValue The value to override the gate with
   */
  public void overrideGate(String gateName, boolean gateValue) {
    nativeCalls.statsigOverrideGate(ref, gateName, null, gateValue);
  }

  /**
   * Overrides a gate with the specified value for a specific ID.
   *
   * @param gateName The name of the gate to override
   * @param userId The ID to override the gate for
   * @param gateValue The value to override the gate with
   */
  public void overrideGate(String gateName, boolean gateValue, String userId) {
    nativeCalls.statsigOverrideGate(ref, gateName, userId, gateValue);
  }

  /**
   * Overrides an experiment with the specified value.
   *
   * @param experimentName The name of the experiment to override
   * @param experimentValue The value to override the experiment with
   */
  public void overrideExperiment(String experimentName, Map<String, Object> experimentValue) {
    nativeCalls.statsigOverrideExperiment(ref, experimentName, null, experimentValue);
  }

  /**
   * Overrides an experiment with the specified value for a specific ID.
   *
   * @param experimentName The name of the experiment to override
   * @param userId The ID to override the experiment for
   * @param experimentValue The value to override the experiment with
   */
  public void overrideExperiment(
      String experimentName, Map<String, Object> experimentValue, String userId) {
    nativeCalls.statsigOverrideExperiment(ref, experimentName, userId, experimentValue);
  }

  /**
   * Overrides a dynamic config with the specified value.
   *
   * @param dynamicConfigName The name of the dynamic config to override
   * @param dynamicConfigValue The value to override the dynamic config with
   */
  public void overrideDynamicConfig(
      String dynamicConfigName, Map<String, Object> dynamicConfigValue) {
    nativeCalls.statsigOverrideDynamicConfig(ref, dynamicConfigName, null, dynamicConfigValue);
  }

  /**
   * Overrides a dynamic config with the specified value for a specific ID.
   *
   * @param dynamicConfigName The name of the dynamic config to override
   * @param userId The ID to override the dynamic config for
   * @param dynamicConfigValue The value to override the dynamic config with
   */
  public void overrideDynamicConfig(
      String dynamicConfigName, Map<String, Object> dynamicConfigValue, String userId) {
    nativeCalls.statsigOverrideDynamicConfig(ref, dynamicConfigName, userId, dynamicConfigValue);
  }

  /**
   * Overrides a layer with the specified value.
   *
   * @param layerName The name of the layer to override
   * @param layerValue The value to override the layer with
   */
  public void overrideLayer(String layerName, Map<String, Object> layerValue) {
    nativeCalls.statsigOverrideLayer(ref, layerName, null, layerValue);
  }

  /**
   * Overrides a layer with the specified value for a specific ID.
   *
   * @param layerName The name of the layer to override
   * @param userId The ID to override the layer for
   * @param layerValue The value to override the layer with
   */
  public void overrideLayer(String layerName, Map<String, Object> layerValue, String userId) {
    nativeCalls.statsigOverrideLayer(ref, layerName, userId, layerValue);
  }

  /**
   * Overrides an experiment with the specified group name.
   *
   * @param experimentName The name of the experiment to override
   * @param groupName The group name to override the experiment with
   */
  public void overrideExperimentByGroupName(String experimentName, String groupName) {
    nativeCalls.statsigOverrideExperimentByGroupName(ref, experimentName, null, groupName);
  }

  /**
   * Overrides an experiment with the specified group name for a specific ID.
   *
   * @param experimentName The name of the experiment to override
   * @param userId The ID to override the experiment for
   * @param groupName The group name to override the experiment with
   */
  public void overrideExperimentByGroupName(
      String experimentName, String groupName, String userId) {
    nativeCalls.statsigOverrideExperimentByGroupName(ref, experimentName, userId, groupName);
  }

  /**
   * Overrides a parameter store with the specified value.
   *
   * @param parameterStoreName The name of the parameter store to override
   * @param parameterStoreValue The value to override the parameter store with
   */
  public void overrideParameterStore(
      String parameterStoreName, Map<String, Object> parameterStoreValue) {
    nativeCalls.statsigOverrideParameterStore(ref, parameterStoreName, null, parameterStoreValue);
  }

  /**
   * Overrides a parameter store with the specified value for a specific ID.
   *
   * @param parameterStoreName The name of the parameter store to override
   * @param userId The ID to override the parameter store for
   * @param parameterStoreValue The value to override the parameter store with
   */
  public void overrideParameterStore(
      String parameterStoreName, Map<String, Object> parameterStoreValue, String userId) {
    nativeCalls.statsigOverrideParameterStore(ref, parameterStoreName, userId, parameterStoreValue);
  }

  /**
   * Removes all overrides for the specified gate.
   *
   * @param gateName The name of the gate to remove overrides for
   */
  public void removeGateOverride(String gateName) {
    nativeCalls.statsigRemoveGateOverride(ref, gateName, null);
  }

  /**
   * Removes overrides for the specified gate and ID.
   *
   * @param gateName The name of the gate to remove overrides for
   * @param userId The ID to remove overrides for
   */
  public void removeGateOverride(String gateName, String userId) {
    nativeCalls.statsigRemoveGateOverride(ref, gateName, userId);
  }

  /**
   * Removes all overrides for the specified dynamic config.
   *
   * @param configName The name of the dynamic config to remove overrides for
   */
  public void removeDynamicConfigOverride(String configName) {
    nativeCalls.statsigRemoveDynamicConfigOverride(ref, configName, null);
  }

  /**
   * Removes overrides for the specified dynamic config and ID.
   *
   * @param configName The name of the dynamic config to remove overrides for
   * @param userId The ID to remove overrides for
   */
  public void removeDynamicConfigOverride(String configName, String userId) {
    nativeCalls.statsigRemoveDynamicConfigOverride(ref, configName, userId);
  }

  /**
   * Removes all overrides for the specified experiment.
   *
   * @param experimentName The name of the experiment to remove overrides for
   */
  public void removeExperimentOverride(String experimentName) {
    nativeCalls.statsigRemoveExperimentOverride(ref, experimentName, null);
  }

  /**
   * Removes overrides for the specified experiment and ID.
   *
   * @param experimentName The name of the experiment to remove overrides for
   * @param userId The ID to remove overrides for
   */
  public void removeExperimentOverride(String experimentName, String userId) {
    nativeCalls.statsigRemoveExperimentOverride(ref, experimentName, userId);
  }

  /**
   * Removes all overrides for the specified layer.
   *
   * @param layerName The name of the layer to remove overrides for
   */
  public void removeLayerOverride(String layerName) {
    nativeCalls.statsigRemoveLayerOverride(ref, layerName, null);
  }

  /**
   * Removes overrides for the specified layer and ID.
   *
   * @param layerName The name of the layer to remove overrides for
   * @param userId The ID to remove overrides for
   */
  public void removeLayerOverride(String layerName, String userId) {
    nativeCalls.statsigRemoveLayerOverride(ref, layerName, userId);
  }

  /**
   * Removes overrides for the specified parameter store.
   *
   * @param parameterStoreName The name of the parameter store to remove overrides for
   */
  public void removeParameterStoreOverride(String parameterStoreName) {
    nativeCalls.statsigRemoveParameterStoreOverride(ref, parameterStoreName, null);
  }

  /**
   * Removes overrides for the specified parameter store and ID.
   *
   * @param parameterStoreName The name of the parameter store to remove overrides for
   * @param userId The ID to remove overrides for
   */
  public void removeParameterStoreOverride(String parameterStoreName, String userId) {
    nativeCalls.statsigRemoveParameterStoreOverride(ref, parameterStoreName, userId);
  }

  /** Removes all overrides for all gates, dynamic configs, experiments, and layers. */
  public void removeAllOverrides() {
    nativeCalls.statsigRemoveAllOverrides(ref);
  }

  public void identify(StatsigUser user) {
    nativeCalls.statsigIdentify(ref, user.getRef());
  }

  /** Private function to log a layer param exposure. */
  void logLayerParamExposure(String layerJson, String param) {
    nativeCalls.statsigLogLayerParamExposure(ref, layerJson, param);
  }

  private static Statsig createErrorStatsigInstance() {
    return new Statsig("INVALID_SECRET_KEY");
  }
}
