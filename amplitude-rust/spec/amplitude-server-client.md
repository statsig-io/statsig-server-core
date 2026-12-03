# Amplitude Client class

Instances of the Amplitude Client class have an Amplitude API Key that's associated with a project. And has a set of other configurations that describe the behaviour of the object.

Types are defined in the [TypeSpec models](amplitude-server-client.tsp).

## constructor

| Input | Type | Required | Behavior |
| --- | --- | --- | --- |
| `api_key` | `string` | Yes | The api key of amplitude project. |
| `configuration` | `Config` | No | Configuration fields for the client.  |

## methods

### `track`

Submits one analytics event.

| Parameter | Type | Required | Behavior |
| --- | --- | --- | --- |
| `event` | `Event` | Yes | The event to submit. |
| `callback` | `function(event: Event, statusCode: int, message?: string)` | No | Reports success or failure with the original event, status code, and optional error message. Client implementations should not necessarily implement this as a functional parameter, but rather use whichever asynchronous pattern is appropriate for the language it's developed in. |

### `identify`

Submit an analytics event with `event_type="$identify"`. Populates the `user_properties` object, and is meant to set the identity of the user. Also extends the object with what's defined in `event_options`, if available.

| Parameter | Type | Required | Behavior |
| --- | --- | --- | --- |
| `identity_operations` | `Identify` | Yes | Operations used to populate `user_properties` on the event. |
| `event_options` | `EventOptions` | Yes | Supplies additional event options.  |
| `callback` | `function(event: Event, statusCode: int, message?: string)` | No | (same as `.track`) |

