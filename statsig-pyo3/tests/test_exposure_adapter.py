import gc
import json
import multiprocessing
import os
import sys
import threading
import weakref
from typing import Any, cast

import pytest

from mock_scrapi import MockScrapi
from statsig_python_core import (
    ExperimentEvaluationOptions,
    Statsig,
    StatsigOptions,
    StatsigUser,
)
from utils import get_test_data_resource


def test_assignments_actions_and_diagnostics(httpserver):
    server = MockScrapi(httpserver)
    server.stub(
        "/v2/download_config_specs/secret-byo.json",
        get_test_data_resource("eval_proj_dcs.json"),
    )
    server.stub("/v1/log_event", '{"success": true}', method="POST")
    records = []

    def accept(batch):
        records.extend(json.loads(batch))
        return True

    sdk = Statsig(
        "secret-byo",
        StatsigOptions(
            specs_url=server.url_for_endpoint("/v2/download_config_specs"),
            log_event_url=server.url_for_endpoint("/v1/log_event"),
            exposure_adapter=accept,
        ),
    )
    try:
        assert sdk.initialize().wait(10)
        name = "test_experiment_no_targeting"
        user = StatsigUser("auto", private_attributes={"secret": "private-marker"})
        groups = {
            g.group_name: g.rule_id for g in sdk.get_experiment_groups(name).groups
        }
        sdk.get_experiment(user, name)
        sdk.get_experiment(user, name)
        sdk.get_experiment(StatsigUser("off"), name, ExperimentEvaluationOptions(True))
        sdk.manually_log_experiment_exposure(StatsigUser("manual"), name)
        sdk.log_event(user, "statsig::diagnostics", "customer")
        assert sdk.flush_events().wait(10)
        assignments = [r for r in records if r["kind"] == "experiment"]
        assert sorted(r["identity"]["userID"] for r in assignments) == [
            "auto",
            "manual",
        ]
        assert all(r["groupID"] == groups[r["groupName"]] for r in assignments)
        assert "private-marker" not in json.dumps(records)
        actions = [
            r
            for r in records
            if r["kind"] == "event" and r.get("eventName") == "statsig::diagnostics"
        ]
        assert [r.get("value") for r in actions] == ["customer"]
        events = server.get_logged_events(include_diagnostics=True)
        assert events and all(
            e["eventName"] == "statsig::diagnostics" and e.get("value") != "customer"
            for e in events
        )
    finally:
        assert sdk.shutdown().wait(10)


def test_shutdown_retries_with_stable_id_and_retains_callable(monkeypatch):
    errors = []
    monkeypatch.setattr(sys, "unraisablehook", lambda event: errors.append(event.exc_type))
    attempts = []
    caller = threading.get_ident()

    def send(batch):
        (record,) = json.loads(batch)
        attempts.append((record["deliveryId"], threading.get_ident()))
        if len(attempts) == 1:
            raise ValueError("destination unavailable")
        if len(attempts) == 2:
            return cast(Any, 1)  # Truthy, but not an explicit acceptance.
        return True

    callback_ref = weakref.ref(send)
    sdk = Statsig(
        "secret-byo", StatsigOptions(disable_network=True, exposure_adapter=send)
    )
    del send
    gc.collect()
    assert callback_ref() is not None
    sdk.log_event(StatsigUser("retry"), "action")
    assert sdk.shutdown().wait(10)
    assert errors == [ValueError]
    stats = sdk.get_exposure_delivery_stats()
    assert stats is not None and stats["accepted"] == 1
    assert len(attempts) == 3
    assert len({delivery_id for delivery_id, _ in attempts}) == 1
    assert all(thread != caller for _, thread in attempts)


@pytest.mark.skipif(not hasattr(os, "fork"), reason="fork requires POSIX")
def test_child_uses_its_own_adapter(tmp_path, capfd):
    inherited_calls = tmp_path / "parent"
    child_calls = tmp_path / "child"

    def write_to(path):
        def send(batch):
            with path.open("a") as out:
                for record in json.loads(batch):
                    out.write(record["eventName"] + "\n")
            return True

        return send

    parent = Statsig(
        "secret-parent",
        StatsigOptions(
            disable_network=True, exposure_adapter=write_to(inherited_calls)
        ),
    )

    def child():
        parent.log_event(StatsigUser("child"), "inherited")
        assert parent.flush_events().wait(10)
        fresh = Statsig(
            "secret-child",
            StatsigOptions(
                disable_network=True, exposure_adapter=write_to(child_calls)
            ),
        )
        fresh.log_event(StatsigUser("child"), "fresh")
        assert fresh.shutdown().wait(10)

    proc = multiprocessing.get_context("fork").Process(target=child)
    try:
        proc.start()
        proc.join(20)
        assert proc.exitcode == 0
        parent.log_event(StatsigUser("parent"), "parent")
    finally:
        if proc.is_alive():
            proc.kill()
            proc.join()
        assert parent.shutdown().wait(10)
    assert capfd.readouterr().err.count("Exposure adapter inherited after fork") == 1
    assert inherited_calls.read_text().splitlines() == ["parent"]
    assert child_calls.read_text().splitlines() == ["fresh"]


def test_reset_during_callback_retries_in_parent_without_waiting_for_customer():
    from statsig_python_core import handle_fork, recover_after_fork

    started = threading.Event()
    release = threading.Event()
    replacement = threading.Event()
    attempts = []

    def send(batch):
        (record,) = json.loads(batch)
        attempts.append(record["deliveryId"])
        if len(attempts) == 1:
            started.set()
            return release.wait(20)
        replacement.set()
        return True

    sdk = Statsig(
        "secret-reset", StatsigOptions(disable_network=True, exposure_adapter=send)
    )
    try:
        sdk.log_event(StatsigUser("parent"), "in-flight")
        assert started.wait(5)
        handle_fork()
        assert recover_after_fork()
        assert replacement.wait(3), "replacement blocked behind the original callback"
        release.set()
        assert sdk.flush_events().wait(10)
        assert len(attempts) == 2
        assert attempts[0] == attempts[1]
    finally:
        release.set()
        assert sdk.shutdown().wait(10)


def test_invalid_adapter_rejected_before_evaluation():
    async def async_send(batch):
        return True

    assert not Statsig.has_shared_instance()
    for invalid in (0, async_send):
        options = StatsigOptions(exposure_adapter=cast(Any, invalid))
        with pytest.raises(TypeError, match="synchronous callable"):
            Statsig("secret-invalid", options)
        with pytest.raises(TypeError, match="synchronous callable"):
            Statsig.new_shared("secret-invalid", options)
        assert not Statsig.has_shared_instance()
