package com.statsig;

import static org.junit.jupiter.api.Assertions.*;

import com.alibaba.fastjson2.JSON;
import com.alibaba.fastjson2.JSONObject;
import java.io.IOException;
import java.lang.ref.WeakReference;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import okhttp3.mockwebserver.Dispatcher;
import okhttp3.mockwebserver.MockResponse;
import okhttp3.mockwebserver.MockWebServer;
import okhttp3.mockwebserver.RecordedRequest;
import okio.GzipSource;
import okio.Okio;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;

public class ExposureAdapterTest {
  private static final String EXPERIMENT = "test_experiment_no_targeting";
  private final MockWebServer server = new MockWebServer();
  private final List<JSONObject> httpEvents = new CopyOnWriteArrayList<>();
  private Statsig sdk;

  private void start(ExposureAdapter adapter) throws Exception {
    String specs = TestUtils.loadJsonFromFile("../statsig-rust/tests/data/eval_proj_dcs.json");
    server.setDispatcher(
        new Dispatcher() {
          @Override
          public MockResponse dispatch(RecordedRequest request) {
            if (request.getPath().contains("download_config_specs")) {
              return new MockResponse().setBody(specs);
            }
            if (!request.getPath().contains("log_event")) {
              return new MockResponse().setResponseCode(404);
            }
            try {
              String body =
                  "gzip".equals(request.getHeader("Content-Encoding"))
                      ? Okio.buffer(new GzipSource(request.getBody())).readUtf8()
                      : request.getBody().readUtf8();
              httpEvents.addAll(
                  JSON.parseObject(body).getJSONArray("events").toJavaList(JSONObject.class));
            } catch (IOException e) {
              throw new AssertionError(e);
            }
            return new MockResponse().setBody("{\"success\":true}");
          }
        });
    server.start();
    StatsigOptions options =
        new StatsigOptions.Builder()
            .setSpecsUrl(server.url("/v2/download_config_specs").toString())
            .setLogEventUrl(server.url("/v1/log_event").toString())
            .setExposureAdapter(adapter)
            .build();
    sdk = new Statsig("secret-java-byo-test", options);
    sdk.initialize().get(10, TimeUnit.SECONDS);
  }

  @AfterEach
  public void stop() throws Exception {
    try {
      if (sdk != null) sdk.shutdown().get(10, TimeUnit.SECONDS);
    } finally {
      server.shutdown();
    }
  }

  private StatsigUser user(String id) {
    return new StatsigUser.Builder()
        .setUserID(id)
        .setPrivateAttributes(Collections.singletonMap("private", "private-marker"))
        .build();
  }

  @Test
  public void routesAssignmentsAndCustomerEventsWhileDiagnosticsUseHttp() throws Exception {
    List<JSONObject> records = new CopyOnWriteArrayList<>();
    start(json -> records.addAll(JSON.parseArray(json).toJavaList(JSONObject.class)));
    long before = System.currentTimeMillis();
    sdk.getExperiment(user("auto"), EXPERIMENT);
    sdk.getExperiment(user("auto"), EXPERIMENT);
    sdk.getExperiment(user("suppressed"), EXPERIMENT, new GetExperimentOptions(true));
    sdk.manuallyLogExperimentExposure(user("manual"), EXPERIMENT);
    sdk.logEvent(user("action"), "statsig::diagnostics", "customer-value");
    sdk.flushEvents().get(10, TimeUnit.SECONDS);

    List<ExperimentGroup> groups = sdk.getExperimentGroups(EXPERIMENT).groups;
    for (String id : new String[] {"auto", "manual"}) {
      List<JSONObject> assigned = new java.util.ArrayList<>();
      for (JSONObject record : records) {
        if ("experiment".equals(record.getString("kind"))
            && id.equals(record.getJSONObject("identity").getString("userID")))
          assigned.add(record);
      }
      assertEquals(1, assigned.size(), records.toString());
      JSONObject assignment = assigned.get(0);
      assertEquals(EXPERIMENT, assignment.getString("name"));
      assertTrue(
          groups.stream()
              .anyMatch(
                  g ->
                      g.groupName.equals(assignment.getString("groupName"))
                          && g.ruleID.equals(assignment.getString("groupID"))));
      assertTrue(assignment.getLongValue("time") >= before);
    }
    assertFalse(records.toString().contains("private-marker"));
    assertFalse(records.toString().contains("suppressed"));
    assertEquals(
        1,
        records.stream()
            .filter(
                r ->
                    "event".equals(r.getString("kind"))
                        && "statsig::diagnostics".equals(r.getString("eventName"))
                        && "customer-value".equals(r.getString("value")))
            .count());
    assertFalse(httpEvents.isEmpty());
    assertTrue(
        httpEvents.stream()
            .allMatch(
                e ->
                    "statsig::diagnostics".equals(e.getString("eventName"))
                        && !"customer-value".equals(e.getString("value"))));
  }

  @Test
  public void shutdownRetriesExceptionsAndRejectionsWithSameDeliveryId() throws Exception {
    List<String> ids = new CopyOnWriteArrayList<>();
    start(
        json -> {
          JSONObject record = JSON.parseArray(json).getJSONObject(0);
          ids.add(record.getString("deliveryId"));
          if (ids.size() == 1) throw new IllegalStateException("destination unavailable");
          return ids.size() == 3;
        });
    sdk.logEvent(user("retry"), "purchase");
    sdk.shutdown().get(10, TimeUnit.SECONDS);
    sdk = null;
    assertEquals(3, ids.size());
    assertNotNull(ids.get(0));
    assertEquals(1, ids.stream().distinct().count());
    assertFalse(httpEvents.stream().anyMatch(e -> "purchase".equals(e.getString("eventName"))));
  }

  private WeakReference<ExposureAdapter> closeSdkAndDropAdapter() throws Exception {
    List<String> received = new CopyOnWriteArrayList<>();
    ExposureAdapter adapter = received::add;
    WeakReference<ExposureAdapter> reference = new WeakReference<>(adapter);
    start(adapter);
    sdk.logEvent(user("lifetime"), "purchase");
    sdk.shutdown().get(10, TimeUnit.SECONDS);
    sdk = null;
    assertFalse(received.isEmpty());
    return reference;
  }

  @Test
  public void releasesAdapterAfterShutdownAndSdkCollection() throws Exception {
    WeakReference<ExposureAdapter> reference = closeSdkAndDropAdapter();
    long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
    while (reference.get() != null && System.nanoTime() < deadline) {
      System.gc();
      Thread.sleep(25);
    }
    assertNull(reference.get(), "JNI retained the adapter after SDK collection");
  }

  private Statsig takeSdk() {
    Statsig lastReference = sdk;
    sdk = null;
    return lastReference;
  }

  private static class UserThatWaitsForCleanup extends StatsigUser {
    boolean waitForCleanup;

    UserThatWaitsForCleanup() {
      super(new StatsigUser.Builder().setUserID("last-use"));
    }

    @Override
    long getRef() {
      if (waitForCleanup) {
        // The SDK handle argument has already been evaluated. Run a real cleaner before JNI.
        CountDownLatch cleaned = new CountDownLatch(1);
        ResourceCleaner.register(new Object(), cleaned::countDown);
        try {
          long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
          do {
            System.gc();
          } while (!cleaned.await(25, TimeUnit.MILLISECONDS) && System.nanoTime() < deadline);
          assertEquals(0, cleaned.getCount(), "Cleaner did not run during the last call");
        } catch (InterruptedException e) {
          Thread.currentThread().interrupt();
          throw new AssertionError(e);
        }
      }
      return super.getRef();
    }
  }

  @Test
  public void lastGateCheckRetainsNativeHandleWhileCleanerRuns() throws Exception {
    start(null);
    UserThatWaitsForCleanup user = new UserThatWaitsForCleanup();
    // Warm the last-use entry point so the JVM can discard dead local references.
    for (int i = 0; i < 12000; i++) {
      sdk.checkGate(user, "last_use_gate");
    }
    sdk.overrideGate("last_use_gate", true);
    assertTrue(sdk.checkGate(user, "last_use_gate"));
    user.waitForCleanup = true;
    assertTrue(takeSdk().checkGate(user, "last_use_gate"));
  }

  @Test
  public void defaultDeliveryIncludesStandardEventsOnHttp() throws Exception {
    start(null);
    sdk.getExperiment(user("default"), EXPERIMENT);
    sdk.logEvent(user("default"), "purchase");
    sdk.flushEvents().get(10, TimeUnit.SECONDS);
    assertTrue(
        httpEvents.stream()
            .anyMatch(e -> "statsig::config_exposure".equals(e.getString("eventName"))));
    assertTrue(httpEvents.stream().anyMatch(e -> "purchase".equals(e.getString("eventName"))));
  }
}
