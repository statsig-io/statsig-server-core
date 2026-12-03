# Amplitude plugin contract

Plugins process and deliver events through a [Timeline](amplitude-timeline.md).
The [plugin types](amplitude-plugins.tsp) define `PluginType`. The
[server client types](amplitude-server-client.tsp) define `Event` and `Result`.

## BasePlugin

### constructor

create plugin with provided `PluginType`

| Input | Type | Required | Behavior |
| --- | --- | --- | --- |
| `plugin_type` | `PluginType` | Yes | the type of plugin that this is |

### methods

#### `setup`

This method gets invoked either when client is initialized, or after the plugin is added to an existing client

| Parameter | Type | Required | Behavior |
| --- | --- | --- | --- |
| `client` | `Client` | Yes | Supplies the client and its configuration to the plugin. |

#### `execute`

Returns the mutated version of the `Event` or returns `None`.

These are invoked by `timeline.apply` and are meant to enrich or modify events before they reach the destination plugins. If the method returns `None` than the event gets filtered out and doesn't reach the destination plugin.

| Parameter | Type | Required | Behavior |
| --- | --- | --- | --- |
| `event` | `Event` | Yes | The current event being processed by this plugin. |

### properties

| Property | Type | Behavior |
| --- | --- | --- |
| `plugin_type` | `PluginType` | The type of plugin. |

## Before Plugin

Abstract class that extends `BasePlugin`. `PluginType` is 'before'. These are run from `timeline.apply` and are the first set of plugins to be run, and they're run in order of when plugin was added.

## Enrichment Plugin

Abstract class that extends `BasePlugin`. `PluginType` is 'enrichment'. These are run from `timeline.apply` run after all of the `before` plugins are run, and they're run in order of when plugin was added.


## DestinationPlugin

Abstract class that extends `BasePlugin`. `PluginType` is `destination`. These are run after the `enrichment` plugins. The purpose of destination plugins is that they're the final plugin that queues up events before sending them to a destination.

### constructor

Sets `plugin_type` to `destination`. No parameters.

### methods

#### `execute`

Submits the event to the destination and returns a `Result`. The timeline invokes every destination and returns the first destination's result.

| Parameter | Type | Required | Behavior |
| --- | --- | --- | --- |
| `event` | `Event` | Yes | The event that completed the before and enrichment stages. |

| Result field | Type | Behavior |
| --- | --- | --- |
| `event` | `Event` | The instance of the event. |
| `code` | `float64` | The status outcome of the event being sent to destination. |
| `message` | `string` | The optional message that came back with the status. |

#### `flush`

Requests delivery of pending events. Returns a list of results.

No parameters

#### `shutdown`

Stops the destination and releases its resources. The timeline calls this on
destinations in registration order. No parameters.

## AmplitudeDestinationPlugin

Extends `DestinationPlugin`. Sends events to Amplitude event server API (defined by `serverUrl`). This plugin gets instantiated and added to the client's timeline by default.

### constructor

Keeps a reference to the client Configuration. Creates an in-memory storage that events are queued in the order they're tracked.

### methods

#### `setup`

Extends from DestinationPlugin like usual

| Parameter | Type | Required | Behavior |
| --- | --- | --- | --- |
| `client` | `Client` | Yes | Supplies the configuration. |

#### `execute`

Pushes the event to the queue. Schedules the queue to `flush` later, depending on the logic provided by the `client`. 

e.g.) if `client.flushIntervalMillis=2000` schedule it to flush in 2 seconds, if it isn't already scheduled


| Parameter | Type | Required | Behavior |
| --- | --- | --- | --- |
| `event` | `Event` | Yes | The event received from the client's timeline. |

| Result | Type | Behavior |
| --- | --- | --- |
| Delivery outcome | `Result` | Completes when the delivery outcome for the event is received. The result carries the event, code, and message. |

#### `flush`

Take the queue of stored events, break them up into a set of batches, depending on client provided `flush_queue_size` and invoke `send` on them

#### `send`

Sends a list of event provided by `flush` over HTTP, based on the client configuration.

* If no API key is provided, resolve events with code=400 and message=`Event rejected due to missing API key` without even attempting to send
* If status code is success (>=200, <400), resolve all of the events with code=${statusCode}
* If status code is 400 (Bad Request)
  * If response contains `error`, and error starts with `Invalid API key:`, then reject all of the events with message=`Invalid API Key Error`, code=400
  * If response contains `missing_fields`, then reject all events with message=`Request missing required field: ${missing_fields}`, code=400
  * If response contains `events_with_invalid_fields`, `events_with_missing_fields`, `events_with_invalid_id_lengths`, then take the indices from those three arrays, and the events that match those index will reject with `code=400` and the error is response `body`; any other events will be requeued
* If status code is 413 (Content Too Large), then cut the `flushQueueSize` in half, and then requeue the events
* If status code is 429 (Too Many Requests):
  * If the response lists an event's user_id or device_id under `exceeded_daily_quota_users` or `exceeded_daily_quota_devices`, those events are rejected with `Exceeded daily quota" and is not retried.`
  * If response body includes a `throttled_events` array, than that array provides a list of indexes of the events that are being `throttled`. Take that list of events and schedule them to be requeued after `throttleTimeout` (which has a default of 30_000ms)
  * Any events with an index not present in `throttled_events` is set to requeue
* Any other errors, schedule a requeue

Each event starts with zero retries. When a response calls for requeueing an event, increment its retry count and schedule another attempt if the event has retries remaining under `config.flush_max_retries`. If the event has used all its retries, reject it with code 500 and message `Event rejected due to exceeded retry count`.

Resolve each event's callback or asynchronous result as soon as that event reaches a final outcome, even if other events from the same request are still waiting to retry.

#### `shutdown`

`flush` all unsent queued events, regardless of scheduling and then shut down the plugin.
