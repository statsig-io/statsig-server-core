<h1 align="center">
	<a href="https://statsig.com/?ref=gh_server_core">
		<img src="https://github.com/statsig-io/js-client-monorepo/assets/95646168/ae5499ed-20ff-4584-bf21-8857f800d485" />
	</a>
    <div />
	<a href="https://statsig.com/?ref=gh_server_core">Statsig</a>
</h1>

<p align="center">
	<a href="https://github.com/statsig-io/statsig-server-core/blob/main/LICENSE">
        	<img src="https://img.shields.io/badge/license-ISC-blue.svg?colorA=1b2528&colorB=ccfbc7&style=for-the-badge">
    	</a>
	<a href="https://www.npmjs.com/package/@statsig/statsig-node-core">
        	<img src="https://img.shields.io/npm/v/@statsig/statsig-node-core.svg?colorA=1b2528&colorB=b2d3ff&style=for-the-badge">
    	</a>
	<a href="https://statsig.com/community?ref=gh_server_core">
        	<img src="https://img.shields.io/badge/slack-statsig-brightgreen.svg?logo=slack&colorA=1b2528&colorB=FFF8BA&style=for-the-badge">
    	</a>
</p>

Statsig helps you move faster with feature gates (feature flags), and/or dynamic configs. It also allows you to run A/B/n tests to validate your new features and understand their impact on your KPIs. If you're new to Statsig, check out our product and create an account at [statsig.com](https://www.statsig.com/?ref=gh_server_core).


## Getting Started

Read through the Node [Documentation](https://docs.statsig.com/server-core/node-core?ref=gh_server_core) or check out the [Samples](https://github.com/statsig-io/statsig-server-core/tree/main/examples/node).

## Experimental forward-proxy enrichment

Import forward-proxy enrichment APIs from the experimental entry point:

```typescript
import {
  ForwardProxyUserEnrichmentProvider,
  StatsigFPUserBuilder,
} from '@statsig/statsig-node-core/experimental';
```

These APIs are unstable and may change or be removed without notice. The FP
classes are also grouped under the explicit `experimental` namespace on the
main module; they are not top-level exports of the main module. `build()`
returns a regular `StatsigUser` for use with the standard evaluation methods.

## Migrating ID-list DataStore snapshots

Core defaults ID lists off, unlike Legacy Node. Set `enableIdLists: true` and
have the existing DataStore explicitly return `true` from
`supportsFeature('id_list_snapshot')` to enable snapshot reads. Config-spec
support alone does not opt an adapter into ID-list keys.

Initialization reads the manifest and every referenced child before installing
the complete candidate. `supportPollingUpdatesFor('id_list_snapshot')` returning
`true`, or having no preference, reloads that cache on `idListsSyncIntervalMs`.
An explicit `false` still allows cache-first initialization but assigns later
refreshes to HTTP. Missing values, malformed snapshots, or rejected reads cause
whole-refresh HTTP fallback; no partial cache or HTTP candidate is installed.
If both sources fail, refresh retains the previous complete snapshot, and an
initialization failure is observable through the ordinary initialization result.

Legacy-compatible children contain condensed `+hash` entries. The manifest's
`size` is the original remote change-log byte cursor, **not** the condensed child
length or member count. A parseable Legacy cache may still be stale relative to
that cursor after a failed Legacy download. The first HTTP reconciliation after
accepting a cache snapshot therefore downloads complete lists from byte zero and
replaces membership atomically. Only a successful reconciliation establishes
cursors for later incremental HTTP requests. Failed reconciliation leaves the
previous snapshot intact and retries from zero.

The fixed-key manifest/children format is not transactional: reading every child
and atomically installing the in-memory candidate cannot prove that an external
writer published all keys in one generation. Fail-closed/no-Statsig-fallback mode
is deferred; this phase intentionally retains HTTP fallback. Do not treat config
specs fallback settings as an ID-list no-network guarantee.

Read support does not grant write permission. To enable write-back, explicitly
return `true` from both `supportsFeature('id_list_snapshot')` and
`supportsFeature('id_list_snapshot_write')`. The write capability defaults to
`false`; read-only adapters and adapters without the callback receive no ID-list
writes. `enableIdLists` remains required, and the polling preference controls
refresh ownership, not permission to write. Unknown feature names should return
`false` rather than being accepted by a catch-all capability callback.

With both capabilities enabled, a validated HTTP refresh writes condensed
children and then the manifest back through DataStore. Cache reads do not echo
writes. Write-back is best-effort: a failed write is reported through SDK logging
and metrics without discarding the fresh in-memory snapshot. Manifest-last writes
reduce partial publication, but do not make the fixed-key format transactional.

After a complete successful write, unchanged ID-list manifests skip snapshot
copying, serialization and DataStore writes. This compares ID-list metadata, not
DCS LCUT. Failed or cancelled publications remain retryable, including a return
to a previously persisted manifest after a partial write. Cache replacement or
cache-read failure, and disabling then re-enabling write support, invalidate the
checkpoint. Unchanged ticks do not renew DataStore timestamps or adapter-defined
TTLs; this is change-driven persistence, not a periodic cache lease or a guarantee
that externally evicted keys are detected without reading them.

### Fork limitation

Automatic post-fork refresh of DataStore-backed ID lists is not supported in this
change. Fork before constructing and initializing the SDK and DataStore in each
worker; recovery of an already-initialized, inherited DataStore-backed instance
is deferred. Existing best-effort restart logic is not a fork-safety guarantee.
Ordinary non-fork reads, polling, HTTP fallback, and shutdown remain in scope.

## Packages

Bindings

- Node [[npm](https://www.npmjs.com/package/@statsig/statsig-node-core)] [[source](https://github.com/statsig-io/statsig-server-core/blob/main/statsig-node)] [[docs](https://docs.statsig.com/server-core/node-core?ref=gh_server_core)] 

- Python [[pypi](https://pypi.org/project/statsig-python-core)] [[source](https://github.com/statsig-io/statsig-server-core/blob/main/statsig-pyo3)] [[docs](https://docs.statsig.com/server-core/python-core?ref=gh_server_core)] 

- PHP [[packagist](https://packagist.org/packages/statsig/statsig-php-core)] [[source](https://github.com/statsig-io/statsig-server-core/blob/main/statsig-php)] [[docs](https://docs.statsig.com/server-core/php-core?ref=gh_server_core)] 

- Java [[maven](https://search.maven.org/artifact/com.statsig/javacore)] [[source](https://github.com/statsig-io/statsig-server-core/tree/main/statsig-java)] [[docs](https://docs.statsig.com/server-core/java-core?ref=gh_server_core)] 

- Rust [[crates.io](https://crates.io/crates/statsig-rust)] [[source](https://github.com/statsig-io/statsig-server-core/tree/main/statsig-rust)] [[docs](https://docs.statsig.com/server-core/rust-core?ref=gh_server_core)] 

- Elixir [[hex](https://hex.pm/packages/statsig_elixir)] [[source](https://github.com/statsig-io/statsig-server-core/tree/main/statsig-elixir)] [[docs](https://docs.statsig.com/server-core/elixir-core?ref=gh_server_core)] 



## Community

If you need any assitance or just have a question, feel free to reach out to us on [Slack](https://statsig.com/community?ref=gh_server_core).

## Experimental exposure adapter

Resolve the adapter's `send` promise with exactly `{ accepted: true }` after
accepting the entire batch. Extra properties, including a destination receipt ID,
cause a retry. A retry can deliver the same record again. Use its `deliveryId`
to deduplicate. Every callback promise must settle. Set a timeout on destination
I/O. With bounded callback recovery, one expired callback can overlap a fresh
batch. If both callbacks stay blocked, delivery cannot make progress.

The SDK sends up to 100 records per batch and attempts delivery up to three
times, waiting 100 ms and then 200 ms between rejected attempts. These limits
are fixed for the experimental adapter. A callback timeout is separate from a
rejection.

The default HTTP queue drops the incoming event when full. Existing events and
in-flight retries keep their reservations.

With the HTTP queue optimization, `retainedBytes` includes a conservative wire-size
reservation for queued exposures. Drained, retrying, and in-flight events use
their serialized sizes. HTTP envelope bytes are excluded.
