# frozen_string_literal: true

require 'amplitude'
require 'minitest/autorun'
require 'securerandom'
require 'timeout'

class LiveSmokeTest < Minitest::Test
  def test_sends_live_identify_and_track
    flush_interval_ms = 3_000
    client = live_client(flush_interval_ms)
    run_id = "ruby-#{SecureRandom.uuid}"
    user_id = "sdk-smoke-#{run_id}"
    puts "Ruby smoke run #{run_id}, user ID #{user_id}"
    properties = { smoke_run_id: run_id, sdk: 'ruby' }
    operations = Amplitude::Identify.new.set('sdk_smoke_run_id', run_id)
    completed = Queue.new
    record = recorder(completed)

    started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    Timeout.timeout(2) do
      assert_nil client.identify(operations, user_id: user_id, &record)
      (1..3).each do |number|
        assert_nil client.track(
          'SDK Smoke Test',
          user_id: user_id,
          event_properties: properties.merge(track_number: number),
          &record
        )
      end
    end

    results = Timeout.timeout(15) { Array.new(4) { completed.pop } }
    assert_equal [200] * 4, results.map(&:first), results.filter_map(&:last).join(', ')
    elapsed = Process.clock_gettime(Process::CLOCK_MONOTONIC) - started
    assert_operator elapsed, :>=, flush_interval_ms / 1_000.0
    puts 'Amplitude accepted the Ruby smoke batch after the three-second timer (HTTP 200)'
  ensure
    client&.shutdown
  end

  def test_sends_live_event_on_shutdown
    client = live_client(10_000)
    run_id = "ruby-shutdown-#{SecureRandom.uuid}"
    user_id = "sdk-smoke-#{run_id}"
    puts "Ruby shutdown smoke run #{run_id}, user ID #{user_id}"
    completed = Queue.new

    code, message = Timeout.timeout(9) do
      assert_nil(client.track(
        'SDK Smoke Test Shutdown',
        user_id: user_id,
        event_properties: { smoke_run_id: run_id, sdk: 'ruby' },
        &recorder(completed)
      ))
      client.shutdown
      completed.pop
    end

    assert_equal 200, code, message
    puts 'Amplitude accepted the Ruby shutdown event (HTTP 200)'
  end

  def test_sends_more_events_than_the_flush_queue_size
    queue_size = 3
    event_count = 5
    client = live_client(10_000, flush_queue_size: queue_size)
    run_id = "ruby-queue-#{SecureRandom.uuid}"
    user_id = "sdk-smoke-#{run_id}"
    puts "Ruby queue-size smoke run #{run_id}, user ID #{user_id}"
    completed = Queue.new
    record = proc do |event, code, message|
      completed << [event.fetch('event_properties').fetch('track_number'), code, message]
    end

    full_batch = Timeout.timeout(8) do
      (1..event_count).each do |number|
        assert_nil client.track(
          'SDK Smoke Test Queue Size',
          user_id: user_id,
          event_properties: { smoke_run_id: run_id, sdk: 'ruby', track_number: number },
          &record
        )
      end
      Array.new(queue_size) { completed.pop }
    end
    assert_equal (1..queue_size).to_a, full_batch.map(&:first).sort
    assert_equal [200] * queue_size, full_batch.map { |_, code, _| code }, full_batch.filter_map(&:last).join(', ')

    remainder = Timeout.timeout(15) do
      client.flush
      Array.new(event_count - queue_size) { completed.pop }
    end
    assert_equal ((queue_size + 1)..event_count).to_a, remainder.map(&:first).sort
    assert_equal [200] * remainder.size, remainder.map { |_, code, _| code }, remainder.filter_map(&:last).join(', ')
    puts "Amplitude accepted a full batch of #{queue_size} before the timer and #{remainder.size} more on flush (HTTP 200)"
  ensure
    client&.shutdown
  end

  def test_sends_bad_api_key
    client = Amplitude.new('bad-api-key')
    assert_raises Amplitude::Error do
      callback = proc do |event, code, message|
        puts "Completed #{event['event_type']}: code=#{code} message=#{message.inspect}"
        # Assert that the code is 400 and the message is 'Invalid API key'
        assert_equal 400, code
        assert_equal 'Invalid API Key Error', message
      end
      client.track('Bad API Key', user_id: 'sdk-smoke-test', &callback)
    end
  end

  private

  def recorder(completed)
    proc do |event, code, message|
      puts "Completed #{event['event_type']}: code=#{code} message=#{message.inspect}"
      completed << [code, message]
    end
  end

  def live_client(flush_interval_ms, **configuration)
    Amplitude.new(
      ENV.fetch('AMPLITUDE_API_KEY'),
      flush_interval_millis: flush_interval_ms,
      server_zone: ENV.fetch('AMPLITUDE_SERVER_ZONE', 'us'),
      **configuration
    )
  end
end
