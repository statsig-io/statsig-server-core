# frozen_string_literal: true

require 'minitest/autorun'
require 'socket'
require 'timeout'
require 'amplitude'

class ClientTest < Minitest::Test
  class TestPlugin < Amplitude::BasePlugin
    attr_reader :client

    def initialize(plugin_type, &execute)
      super(plugin_type)
      @execute = execute
    end

    def setup(client)
      @client = client
    end

    def execute(event)
      @execute.call(event)
    end
  end

  def test_tracks_using_event_name_and_keywords
    request, payload = with_ingestion_server(200) do |client|
      assert_nil client.track(
        'Purchase Completed',
        user_id: 'user-123',
        event_properties: { total: 29.99, items: ['shirt'] },
        user_properties: { plan: 'free' },
        time: 1_234_567_890_000,
        insert_id: 'event-123',
        session_id: 1_234_567_890_000
      )
    end

    assert_equal "POST /2/httpapi HTTP/1.1\r\n", request
    assert_equal 'test-api-key', payload.fetch('api_key')
    assert_equal 1, payload.fetch('events').length
    event = payload.fetch('events').fetch(0)
    assert_equal 'Purchase Completed', event.fetch('event_type')
    assert_match(%r{\Aamplitude-ruby-core/\d+\.\d+\.\d+(?:[-+][\w.+-]+)?\z}, event.fetch('library'))
    assert_equal 'user-123', event.fetch('user_id')
    assert_equal({ 'total' => 29.99, 'items' => ['shirt'] }, event.fetch('event_properties'))
    assert_equal({ 'plan' => 'free' }, event.fetch('user_properties'))
    assert_equal 1_234_567_890_000, event.fetch('time')
    assert_equal 1_234_567_890_000, event.fetch('session_id')
    assert_equal 'event-123', event.fetch('insert_id')
  end

  def test_track_requires_a_string_event_name
    client = Amplitude.new('test-api-key')

    error = assert_raises(Amplitude::Error) { client.track({ 'event_type' => 'Purchase Completed' }, user_id: 'u') }
    assert_equal 'event_type must be a string', error.message
    assert_raises(Amplitude::Error) { client.track(nil, user_id: 'u') }
    assert_raises(ArgumentError) { client.track(user_id: 'u') }
  end

  def test_tracks_event_fields_and_wire_names
    _, payload = with_ingestion_server(200, ingestion_metadata: { source_name: 'default-source' }) do |client|
      assert_nil client.track(
        'Purchase Completed',
        device_id: 'device-123',
        product_id: 'shirt',
        revenue_type: 'purchase',
        groups: { team: %w[north south] },
        library: 'custom-sdk/1.0',
        insert_id: 'override-123'
      )
    end

    event = payload.fetch('events').fetch(0)
    assert_equal 'device-123', event.fetch('device_id')
    assert_equal 'override-123', event.fetch('insert_id')
    assert_equal 'shirt', event.fetch('productId')
    assert_equal 'purchase', event.fetch('revenueType')
    refute event.key?('product_id')
    assert_equal({ 'source_name' => 'default-source' }, event.fetch('ingestion_metadata'))
    assert_equal({ 'team' => %w[north south] }, event.fetch('groups'))
    assert_equal 'custom-sdk/1.0', event.fetch('library')
  end

  def test_track_reports_ingestion_errors_to_the_block
    _, payload = with_ingestion_server(400) do |client|
      completions = []
      error = assert_raises(Amplitude::Error) do
        client.track('App Opened', device_id: 'device-123') { |*args| completions << args }
      end
      assert_equal 'Event rejected due to exceeded retry count', error.message
      assert_equal [
        [{ 'event_type' => 'App Opened', 'device_id' => 'device-123' }, 500, error.message]
      ], completions
    end

    event = payload.fetch('events').fetch(0)
    assert_equal 'device-123', event.fetch('device_id')
    refute event.key?('user_id')
    assert_operator event.fetch('time'), :>, 0
    assert_match(/\A[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}\z/, event.fetch('insert_id'))
  end

  def test_track_reports_ingestion_errors_for_device_only_events
    _, payload = with_ingestion_server(400) do |client|
      error = assert_raises(Amplitude::Error) { client.track('App Opened', device_id: 'device-123') }
      assert_equal 'Event rejected due to exceeded retry count', error.message
    end

    event = payload.fetch('events').fetch(0)
    assert_equal 'device-123', event.fetch('device_id')
    refute event.key?('user_id')
    assert_operator event.fetch('time'), :>, 0
    assert_match(/\A[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}\z/, event.fetch('insert_id'))
  end

  def test_identifies_and_reports_delivery
    request, payload = with_ingestion_server(200) do |client|
      operations = Amplitude::Identify.new
        .set('plan', 'pro')
        .set_once('signup', 'email')
        .append('tags', %w[ruby rust])
        .prepend('history', 'latest')
        .pre_insert('segments', 'early')
        .post_insert('cohorts', 'beta')
        .remove('flags', 'legacy')
        .add('logins', 2.5)
        .unset('old_plan')
      completions = []
      assert_nil(client.identify(
        operations,
        user_id: 'user-123',
        app_version: '1.2',
        time: 1_234_567_890_000,
        insert_id: 'event-123',
        session_id: 1_234_567_890_000
      ) { |*args| completions << args })
      assert_equal 1, completions.size
      event, status, message = completions.first
      assert_equal '$identify', event.fetch('event_type')
      assert_equal 'user-123', event.fetch('user_id')
      assert_equal({ 'plan' => 'pro' }, event.fetch('user_properties').fetch('$set'))
      assert_equal 200, status
      assert_nil message
    end

    assert_equal "POST /2/httpapi HTTP/1.1\r\n", request
    assert_equal 'test-api-key', payload.fetch('api_key')
    event = payload.fetch('events').fetch(0)
    assert_equal 1, payload.fetch('events').length
    assert_equal '$identify', event.fetch('event_type')
    assert_match(/\Aamplitude-ruby-core\//, event.fetch('library'))
    assert_equal 'user-123', event.fetch('user_id')
    assert_equal(
      {
        '$set' => { 'plan' => 'pro' },
        '$setOnce' => { 'signup' => 'email' },
        '$append' => { 'tags' => %w[ruby rust] },
        '$prepend' => { 'history' => 'latest' },
        '$preInsert' => { 'segments' => 'early' },
        '$postInsert' => { 'cohorts' => 'beta' },
        '$remove' => { 'flags' => 'legacy' },
        '$add' => { 'logins' => 2.5 },
        '$unset' => { 'old_plan' => '-' }
      },
      event.fetch('user_properties')
    )
    assert_equal 1_234_567_890_000, event.fetch('time')
    assert_equal 1_234_567_890_000, event.fetch('session_id')
    assert_equal 'event-123', event.fetch('insert_id')
    assert_equal '1.2', event.fetch('app_version')
  end

  def test_identify_overrides_cannot_replace_the_event_type_or_user_properties
    _, payload = with_ingestion_server(200) do |client|
      assert_nil client.identify(
        Amplitude::Identify.new.set('plan', 'pro'),
        user_id: 'user-123',
        event_type: 'Other',
        user_properties: { ignored: true },
        event_properties: { source: 'test' }
      )
    end

    event = payload.fetch('events').fetch(0)
    assert_equal '$identify', event.fetch('event_type')
    assert_equal({ '$set' => { 'plan' => 'pro' } }, event.fetch('user_properties'))
    assert_equal({ 'source' => 'test' }, event.fetch('event_properties'))
  end

  def test_reports_ingestion_errors_and_supports_device_only_events
    _, payload = with_ingestion_server(400) do |client|
      operations = Amplitude::Identify.new.clear_all
      error = assert_raises(Amplitude::Error) { client.identify(operations, device_id: 'device-123') }
      assert_equal 'Event rejected due to exceeded retry count', error.message
    end

    event = payload.fetch('events').fetch(0)
    assert_equal 'device-123', event.fetch('device_id')
    assert_equal({ '$clearAll' => '-' }, event.fetch('user_properties'))
    refute event.key?('user_id')
    assert_operator event.fetch('time'), :>, 0
    assert_match(/\A[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}\z/, event.fetch('insert_id'))
  end

  def test_raises_for_invalid_configuration_and_events
    assert_raises(Amplitude::Error) { Amplitude.new('test-api-key', timeout_ms: -1) }
    client = Amplitude.new('test-api-key')
    assert_raises(Amplitude::Error) { client.track('App Opened') }
    operations = Amplitude::Identify.new.set('plan', 'pro')
    assert_raises(Amplitude::Error) { client.identify(operations) }
    assert_raises(Amplitude::Error) { client.identify(operations.clear_all, user_id: 'user-123') }
  end

  def test_client_runs_plugins_in_stage_order_and_can_remove_them
    _, payload = with_ingestion_server(200) do |client|
      before = TestPlugin.new(:before) do |event|
        event['user_id'] = 'user-123'
        event['event_properties'] = { 'stages' => ['before'] }
        event
      end
      enrichment = TestPlugin.new(:enrichment) do |event|
        event['event_properties']['stages'] << 'enrichment'
        event
      end
      removed = TestPlugin.new(:before) { flunk 'Removed plugin was executed' }
      client.add(enrichment).add(before).add(removed).remove(removed)

      assert_same client, before.client
      assert_equal 3_000, before.client.configuration.timeout_ms
      assert_nil(client.track('App Opened') do |event, code, message|
        assert_equal({ 'event_type' => 'App Opened' }, event)
        assert_equal 200, code
        assert_nil message
      end)
    end
    event = payload.fetch('events').first
    assert_equal 'user-123', event.fetch('user_id')
    assert_equal %w[before enrichment], event.dig('event_properties', 'stages')
  end

  def test_timeline_filters_events_and_returns_first_destination_result
    timeline = Amplitude::Timeline.new
    event = { 'event_type' => 'App Opened' }
    result = timeline.apply(event)
    assert_equal 100, result.code
    assert_equal 'Event not tracked, no destination plugins on the instance', result.message

    calls = []
    first = TestPlugin.new(:destination) do |current|
      calls << :first
      current['event_type'] = 'Only first sees this'
      Amplitude::Result.new(event: current, code: 200, message: '')
    end
    second = TestPlugin.new(:destination) do |current|
      calls << :second
      assert_equal 'App Opened', current.fetch('event_type')
      Amplitude::Result.new(event: current, code: 400, message: 'Rejected')
    end
    timeline.add(first)
    timeline.add(second)
    assert_equal 200, timeline.apply(event).code
    assert_equal %i[first second], calls

    timeline.add(TestPlugin.new(:enrichment) { nil })
    assert_equal 0, timeline.apply(event).code
    assert_equal %i[first second], calls
  end

  def test_opt_out_completes_without_http_status
    client = Amplitude.new('test-api-key', opt_out: true)
    completion = nil
    assert_nil(client.track('App Opened') { |*args| completion = args })
    assert_equal [{ 'event_type' => 'App Opened' }, 0, nil], completion
  end

  def test_queue_settings_batch_sequential_calls
    _, payload = with_ingestion_server(200, flush_interval_millis: 3_000, flush_queue_size: 2) do |client|
      Timeout.timeout(1) do
        assert_nil client.track('First', device_id: 'device-123')
        assert_nil client.identify(Amplitude::Identify.new.set('plan', 'pro'), device_id: 'device-123')
      end
    end
    assert_equal ['First', '$identify'], payload.fetch('events').map { |event| event.fetch('event_type') }
  end

  def test_track_returns_before_a_five_second_flush_interval
    with_ingestion_server(200, flush_interval_millis: 5_000) do |client|
      completed = Queue.new
      caller_thread = Thread.current
      Timeout.timeout(1) do
        assert_nil(client.track('App Opened', device_id: 'device-123') do |event, code, message|
          client.flush
          completed << [event.fetch('event_type'), code, message, Thread.current]
        end)
      end

      assert_empty completed
      assert_equal 200, client.flush.first.first.code
      name, code, message, callback_thread = Timeout.timeout(5) { completed.pop }
      assert_equal ['App Opened', 200, nil], [name, code, message]
      refute_same caller_thread, callback_thread
    end
  end

  def test_flush_interval_sends_a_partial_batch_and_reports_errors_asynchronously
    _, payload = with_ingestion_server(400, flush_interval_millis: 20, flush_queue_size: 2) do |client|
      completed = Queue.new
      started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
      assert_nil(client.track('App Opened', device_id: 'device-123') { |_, code, message| completed << [code, message] })
      assert_equal [500, 'Event rejected due to exceeded retry count'], Timeout.timeout(5) { completed.pop }
      assert_operator Process.clock_gettime(Process::CLOCK_MONOTONIC) - started, :>=, 0.02
    end
    assert_equal 1, payload.fetch('events').length
  end

  def test_retries_with_the_same_payload_and_reports_the_final_status
    completions = []
    requests = with_ingestion_responses([503, 200], flush_max_retries: 1) do |client|
      assert_nil(client.track('App Opened', device_id: 'device-123') { |*args| completions << args })
    end
    assert_equal requests[0], requests[1]
    assert_equal [
      [{ 'event_type' => 'App Opened', 'device_id' => 'device-123' }, 200, nil]
    ], completions
  end

  def test_flush_and_shutdown_drain_pending_events_before_the_interval
    requests = with_ingestion_responses([200, 200], flush_interval_millis: 60_000) do |client|
      destination = Amplitude::AmplitudeDestinationPlugin.new
      client.add(destination)
      event = { 'event_type' => 'App Opened', 'device_id' => 'device-123' }

      pending = destination.execute(event)
      results = Timeout.timeout(5) { client.flush }
      assert_equal [[], [pending.value]], results
      assert_equal 200, pending.value.code

      pending = destination.execute(event)
      Timeout.timeout(5) { client.shutdown }
      assert_equal 200, pending.value.code
      assert_raises(Amplitude::Error) { client.track('App Opened', device_id: 'device-123') }
    end
    assert_equal [1, 1], requests.map { |_, payload| payload.fetch('events').length }
  end

  def test_rejects_missing_key_at_delivery_and_accepts_non_200_success
    client = Amplitude.new('')
    error = assert_raises(Amplitude::Error) { client.track('App Opened', user_id: 'test-user') }
    assert_equal 400, error.status_code
    assert_equal 'Event rejected due to missing API key', error.message

    with_ingestion_server(302) do |client|
      status = nil
      assert_nil(client.track('App Opened', user_id: 'test-user') { |_, code, _| status = code })
      assert_equal 302, status
    end
  end

  def test_handles_request_errors_and_retries_only_valid_events_in_a_partial_400
    [
      [{ error: 'Invalid API key: example' }, 'Invalid API Key Error'],
      [{ missing_fields: 'events' }, 'Request missing required field: events']
    ].each do |body, message|
      results, = deliver_events([[400, body]], %w[one two])
      assert_equal [[400, message]] * 2, results.map { |result| [result.code, result.message] }
    end

    body = {
      'events_with_invalid_fields' => { 'name' => [0] },
      'events_with_missing_fields' => [2],
      'events_with_invalid_id_lengths' => [3]
    }
    results, requests = deliver_events([[400, body], 200], %w[invalid valid missing short-id])
    assert_equal [400, 200, 400, 400], results.map(&:code)
    assert_equal body, JSON.parse(results.first.message)
    assert_equal [requests[0][1]], requests[1]
  end

  def test_splits_an_oversized_batch_and_preserves_event_payloads
    results, requests = deliver_events([413, 200, 200], %w[one two three four])
    assert_equal [200] * 4, results.map(&:code)
    assert_equal requests[0].first(2), requests[1]
    assert_equal requests[0].last(2), requests[2]
  end

  def test_resolves_each_event_while_another_retries_in_the_same_batch
    body = { 'events_with_invalid_fields' => { 'name' => [0] } }
    retry_response = Queue.new
    completed = Queue.new
    requests = with_ingestion_responses(
      [[400, body], -> { Timeout.timeout(5) { retry_response.pop } }],
      flush_interval_millis: 60_000,
      flush_queue_size: 2,
      flush_max_retries: 1
    ) do |client|
      %w[invalid retrying].each do |name|
        assert_nil(client.track(name, user_id: name) do |event, code, message|
          completed << [event.fetch('event_type'), code, message]
        end)
      end

      assert_equal ['invalid', 400, JSON.generate(body)], Timeout.timeout(5) { completed.pop }
      retry_response << 503
      assert_equal ['retrying', 500, 'Event rejected due to exceeded retry count'],
                   Timeout.timeout(5) { completed.pop }
      assert_empty completed
    end
    first, second = requests.map { |_, payload| payload.fetch('events') }
    assert_equal %w[invalid retrying], first.map { |event| event.fetch('event_type') }
    assert_equal [first[1]], second
  end

  def test_rejects_quota_events_and_delays_only_throttled_retries
    body = {
      exceeded_daily_quota_users: { 'quota-user' => 100 },
      exceeded_daily_quota_devices: { 'device-quota-device' => 100 },
      throttled_events: [1]
    }
    started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    results, requests = deliver_events([[429, body], 200, 200], %w[quota-user throttled retry quota-device])
    assert_operator Process.clock_gettime(Process::CLOCK_MONOTONIC) - started, :>=, 0.25
    assert_equal [429, 200, 200, 429], results.map(&:code)
    assert_equal ['Exceeded daily quota'] * 2, [results[0].message, results[3].message]
    assert_equal [requests[0][2]], requests[1]
    assert_equal [requests[0][1]], requests[2]
  end

  private

  def deliver_events(responses, names)
    results = nil
    requests = with_ingestion_responses(
      responses,
      flush_interval_millis: 60_000,
      flush_queue_size: 8,
      flush_max_retries: 1,
      throttle_timeout_millis: 250
    ) do |client|
      names.each { |name| client.track(name, user_id: name, device_id: "device-#{name}") }
      results = Timeout.timeout(5) { client.flush.fetch(0) }
    end
    [results, requests.map { |_, payload| payload.fetch('events') }]
  end

  def with_ingestion_server(status, **configuration)
    with_ingestion_responses([status], **configuration) { |client| yield client }.first
  end

  def with_ingestion_responses(statuses, **configuration)
    server = TCPServer.new('127.0.0.1', 0)
    worker = Thread.new do
      statuses.map do |response|
        socket = server.accept
        request = socket.gets
        headers = {}
        while (line = socket.gets) && line != "\r\n"
          name, value = line.split(':', 2)
          headers[name.downcase] = value.strip
        end
        payload = JSON.parse(socket.read(Integer(headers.fetch('content-length'))))
        response = response.call if response.respond_to?(:call)
        status, response_body = Array(response)
        response_body = response_body ? JSON.generate(response_body) : ''
        socket.write("HTTP/1.1 #{status} Test\r\nContent-Length: #{response_body.bytesize}\r\n" \
                     "Connection: close\r\n\r\n#{response_body}")
        [request, payload]
      ensure
        socket&.close
      end
    end
    client = Amplitude.new(
      'test-api-key',
      server_url: "http://127.0.0.1:#{server.addr[1]}/2/httpapi",
      timeout_ms: 3_000,
      **configuration
    )
    yield client
    Timeout.timeout(5) { worker.value }
  ensure
    worker&.kill&.join
    server&.close
  end
end
