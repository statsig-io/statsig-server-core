# Amplitude Timeline class


## constructor

Creates empty list of Plugin instances

| Input | Type | Required | Behavior |
| --- | --- | --- | --- |
| `configuration` | `Config` | No | Stores the supplied configuration. Provide one here or through `setup` before processing an event. |

## methods

### `setup`

Invoked in the constructor of the client. Takes client as argument and holds a reference to the client's "configuration" property

| Parameter | Type | Required | Behavior |
| --- | --- | --- | --- |
| `client` | `Client` | Yes | Reference to an Amplitude client. |

### `add`

Appends a plugin to the "plugins" list

| Parameter | Type | Required | Behavior |
| --- | --- | --- | --- |
| `plugin` | `Plugin` | Yes | instance of the Plugin abstract base class. |

### `remove`

Removes a plugin.

| Parameter | Type | Required | Behavior |
| --- | --- | --- | --- |
| `plugin` | `Plugin` | Yes | removes this plugin instance from the list. |

### `flush`

Invoke flush on all plugins that are of type `destination`. Return the results of all of them as a list.

No parameters

### `apply`

Returns [Result]

Run all of the `execute` methods on every `Before` plugin. Then run any `execute` method on every `Enrichment` plugin.

If any of the plugins return `None` than that means the event is filtered out and don't proceed any further and return result with "code=0" .

The, run `execute` on every `Destination` plugin. Return the `Result` of the first invokation of the plugin. If there were no `Destination` plugins, then "code=100" and message is: `Event not tracked, no destination plugins on the instance`

### `shutdown`

Calls `shutdown` on destination plugins in the same order that they were added.

## properties

| Property | Type | Behavior |
| --- | --- | --- |
| `logger` | `Logger` | reference to the client logger. |
