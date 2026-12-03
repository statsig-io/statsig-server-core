# frozen_string_literal: true

require 'net/http'
require 'securerandom'
require 'timeout'

class Amplitude
  class AmplitudeDestinationPlugin < DestinationPlugin
    LIBRARY = 'amplitude-ruby-core/0.24.4'
    NETWORK_FAILURES = [
      Timeout::Error, SocketError, SystemCallError, IOError, OpenSSL::SSL::SSLError,
      Net::HTTPBadResponse, Net::ProtocolError
    ].freeze
    Context = Struct.new(:event, :payload, :attempts) do
      def initialize(event, payload)
        super(event, payload, 0)
        @mutex = Mutex.new
        @ready = ConditionVariable.new
        @callbacks = []
      end

      def value
        @mutex.synchronize do
          @ready.wait(@mutex) until @result
          @result
        end
      end

      def on_complete(&callback)
        result = @mutex.synchronize do
          unless @result
            @callbacks << callback
            return
          end
          @result
        end
        Thread.new { callback.call(result) }
      end

      def resolve(code, message)
        @mutex.synchronize do
          return [] if @result

          @result = Result.new(event: event, code: code, message: message)
          @ready.broadcast
          callbacks = @callbacks
          @callbacks = []
          callbacks.map { |callback| -> { callback.call(@result) } }
        end
      end
    end

    Batch = Struct.new(:contexts, :deadline, :worker)
    Work = Struct.new(:contexts, :ready_at)
    INVALID_INDEX_FIELDS = %w[
      events_with_invalid_fields events_with_missing_fields events_with_invalid_id_lengths
    ].freeze
    private_constant :LIBRARY, :NETWORK_FAILURES, :Context, :Batch, :Work, :INVALID_INDEX_FIELDS

    def initialize
      super
      @mutex = Mutex.new
      @ready = ConditionVariable.new
      @active = []
      @pending = nil
      @closed = false
    end

    def setup(client)
      @configuration = client.configuration
      @capacity = @configuration.flush_queue_size
      nil
    end

    def execute(event)
      raise Error, 'Destination must be set up before use' unless @configuration

      event = Payload.event(event)
      Payload.validate_event(event)
      if @configuration.api_key.strip.empty?
        return Result.new(event: event, code: 400, message: 'Event rejected due to missing API key')
      end
      enqueue(Context.new(event, ingestion_event(event)))
    rescue Error => failure
      Result.new(event: event, code: failure.status_code, message: failure.message)
    end

    def flush
      drain
    end

    def shutdown
      drain(close: true)
      nil
    end

    private

    def enqueue(context)
      @mutex.synchronize do
        raise Error, 'Destination has been shut down' if @closed

        now = monotonic_time
        if @pending.nil? || @pending.deadline <= now
          batch = Batch.new([context], now + @configuration.flush_interval_millis / 1000.0)
          batch.worker = Thread.new(batch) { |pending| send_batch(pending) }
          @active << batch
          @pending = batch
        else
          @pending.contexts << context
        end

        batch = @pending
        if batch.contexts.length >= @capacity
          @pending = nil
          @ready.broadcast
        end
        context
      end
    end

    def close_batch(batch)
      @mutex.synchronize do
        while @pending.equal?(batch)
          remaining = batch.deadline - monotonic_time
          break unless remaining.positive?

          @ready.wait(@mutex, [remaining, 3600].min)
        end
        @pending = nil if @pending.equal?(batch)
        batch.contexts
      end
    end

    def send_batch(batch)
      contexts = close_batch(batch)
      upload(contexts)
      contexts.map(&:value)
    rescue StandardError => error
      @configuration.logger.error("Amplitude delivery worker failed: #{error.class}")
      contexts = batch.contexts
      dispatch(contexts.flat_map { |context| context.resolve(0, "Amplitude delivery worker failed: #{error.class}") })
      contexts.map(&:value)
    ensure
      @mutex.synchronize { @active.delete(batch) }
    end

    def drain(close: false)
      workers = @mutex.synchronize do
        @closed = true if close
        @pending = nil
        @ready.broadcast
        @active.map(&:worker)
      end
      workers.flat_map(&:value)
    end

    def monotonic_time
      Process.clock_gettime(Process::CLOCK_MONOTONIC)
    end

    def ingestion_event(event)
      event = event.dup
      event['time'] ||= (Time.now.to_r * 1000).to_i
      event['insert_id'] ||= SecureRandom.uuid
      event['plan'] ||= @configuration.plan
      event['ingestion_metadata'] ||= @configuration.ingestion_metadata
      Payload::WIRE_NAMES.each { |name, wire| event[wire] = event.delete(name) if event.key?(name) }
      { 'library' => LIBRARY }.merge(event.compact)
    end

    def upload(contexts)
      scheduled = [Work.new(contexts, monotonic_time)]
      until scheduled.empty?
        index = scheduled.each_index.min_by { |i| scheduled[i].ready_at }
        work = scheduled.delete_at(index)
        delay = work.ready_at - monotonic_time
        sleep(delay) if delay.positive?

        capacity = @mutex.synchronize { @capacity }
        if work.contexts.length > capacity
          remaining = work.contexts.slice!(capacity..)
          scheduled.unshift(Work.new(remaining, work.ready_at))
        end

        status, raw = attempt(JSON.generate(api_key: @configuration.api_key, events: work.contexts.map(&:payload)))
        @mutex.synchronize { @capacity = [@capacity / 2, 1].max } if status == 413
        body = response_body(raw)
        retries = Hash.new { |groups, delay| groups[delay] = [] }
        callbacks = []
        work.contexts.each_with_index do |context, event_index|
          action, message = disposition(status, raw, body, context.payload, event_index)
          if action == :done
            callbacks.concat(context.resolve(status, message))
          elsif context.attempts == @configuration.flush_max_retries
            callbacks.concat(context.resolve(500, 'Event rejected due to exceeded retry count'))
          else
            delay = if action == :throttle
                      @configuration.throttle_timeout_millis / 1000.0
                    else
                      (100 << [context.attempts, 4].min) / 1000.0
                    end
            context.attempts += 1
            retries[delay] << context
          end
        end
        dispatch(callbacks)

        now = monotonic_time
        retries.each do |delay, pending|
          size = status == 413 ? [pending.length / 2, 1].max : pending.length
          pending.each_slice(size) { |chunk| scheduled << Work.new(chunk, now + delay) }
        end
      end
    end

    def dispatch(callbacks)
      # The upload worker stays independent so a callback can flush or shut down the client.
      Thread.new { callbacks.each(&:call) } unless callbacks.empty?
    end

    def response_body(raw)
      parsed = JSON.parse(raw)
      parsed.is_a?(Hash) ? parsed : {}
    rescue JSON::ParserError
      {}
    end

    def disposition(status, raw, body, event, index)
      return [:done, ''] if (200...400).cover?(status)

      if status == 400
        error = body['error']
        if error.is_a?(String) && (error.start_with?('Invalid API key:') || error == 'Invalid API key')
          return [:done, 'Invalid API Key Error']
        end

        missing = body['missing_fields'] || body['missing_field']
        if missing
          fields = missing.is_a?(String) ? missing : JSON.generate(missing)
          return [:done, "Request missing required field: #{fields}"]
        end

        if INVALID_INDEX_FIELDS.any? { |field| includes_index?(body[field], index) }
          return [:done, raw]
        end
      elsif status == 429
        quota_exceeded = %w[user_id device_id].zip(%w[exceeded_daily_quota_users exceeded_daily_quota_devices]).any? do |identity, field|
          id = event[identity]
          ids = body[field]
          id && (ids.is_a?(Hash) || ids.is_a?(Array)) && ids.include?(id)
        end
        return [:done, 'Exceeded daily quota'] if quota_exceeded
        return [:throttle, nil] if includes_index?(body['throttled_events'], index)
      end

      [:retry, nil]
    end

    def includes_index?(indices, index)
      case indices
      when Hash then indices.values.any? { |values| includes_index?(values, index) }
      when Array then indices.any? { |value| index.eql?(value) }
      else index.eql?(indices)
      end
    end

    def attempt(body)
      uri = @configuration.upload_uri
      timeout = @configuration.timeout_ms / 1000.0
      request = Net::HTTP::Post.new(uri.request_uri, 'Content-Type' => 'application/json')
      request.body = body
      http = Net::HTTP.new(uri.hostname, uri.port)
      http.use_ssl = uri.scheme == 'https'
      http.open_timeout = http.read_timeout = http.write_timeout = timeout
      http.max_retries = 0
      response = Timeout.timeout(timeout) { http.start { |session| session.request(request) } }
      [response.code.to_i, response.body.to_s]
    rescue *NETWORK_FAILURES => error
      @configuration.logger.warn("Amplitude HTTP client error: #{error.class}")
      [0, '']
    end
  end
end
