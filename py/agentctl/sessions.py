"""One registry and lifecycle authority across native terminals and turn runners."""
from __future__ import annotations

import json
import math
import os
import re
import subprocess
import sys
import time
import uuid
from collections.abc import Sequence
from dataclasses import asdict
from pathlib import Path

from agentctl import agent, launch_spec, orientation
from agentctl.client import HerdrClient, _bounded_control_command
from agentctl.errors import AgentDeliveryError, HerdrRunError
from agentctl.jsonx import as_mapping
from agentctl.profiles import (
    check_required_env,
    effective_environment,
    reasoning_arguments,
    required_env_for_launch,
    validate_muse_headless_arguments,
    validate_structured_harness_argument_conflicts,
)
from agentctl.subagents import (
    LIST_PROBE_TIMEOUT, AgentRecord, ManagedAgents, _WorkspaceClient,
    _clear_session_selectors_naming, _name, _native_session,
    _spec_native_session, resolve_purpose, validated_purpose,
)

# Both editions accept --mode headless --harness codex and they don't mean
# the same lane (#1233 headless-codex), so the refusals a caller meets when
# they wanted the wrapper say which mechanism answered them.
_TURN_RUNNER_BOUNDARY = (
    "; this edition's headless mode is the turn-runner (adapter=turn-runner), "
    "not the Rust harness-wrapper, whose Claude/Codex/Muse/Pi/Antigravity records it "
    "can't run"
)


class Sessions(ManagedAgents):
    """Route all public operations through one generation-locked session record."""

    def __init__(self, client: HerdrClient | None = None, registry: str | Path = ".agentctl") -> None:
        super().__init__(client or HerdrClient(), registry)

    def _worker(self, record: AgentRecord, action: str, **options: object) -> dict[str, object]:
        if record.runtime_home is None:
            raise AgentDeliveryError("turn-runner session has no runtime directory")
        environment = dict(os.environ)
        environment["HERDR_SUBAGENTS_HOME"] = record.runtime_home
        command = [sys.executable, str(Path(__file__).with_name("worker_rpc.py"))]
        # The adapter process may be interrupted after committing a request. Keep
        # its canonical record and report uncertainty rather than retrying it.
        try:
            completed = subprocess.run(command,
                input=json.dumps({"action": action, "name": record.name, **options}),
                text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                env=environment, timeout=900 if action == "migrate" else 90)
        except subprocess.TimeoutExpired as exc:
            raise AgentDeliveryError(f"runtime {action} timed out; inspect session state before retrying") from exc
        try:
            result = as_mapping(json.loads(completed.stdout), "runtime response")
        except (ValueError, TypeError) as exc:
            raise AgentDeliveryError(f"runtime {action} returned no valid receipt: {completed.stderr.strip()}") from exc
        if completed.returncode:
            raise AgentDeliveryError(str(result.get("error", "runtime operation failed")))
        return result

    @staticmethod
    def _capabilities(record: AgentRecord) -> list[str]:
        result = ["send", "status", "read", "wait", "stop", "attach", "pause", "resume"]
        if record.mode == "headless":
            result.extend(("final-answer", "reset", "migrate", "repair"))
        else:
            result.append("terminal-snapshot")
        if record.adapter in ("herdr", "herdr-pane", "herdr-foreign", "herdr-relay"):
            # Goals are slash commands, which a relayed pane cannot take.
            result.extend(("drain", "bind-session") if record.adapter == "herdr-relay"
                          else ("drain", "goal", "bind-session"))
        if record.adapter == "herdr":
            result.append("move")
        if record.adapter in ("herdr", "herdr-foreign", "herdr-pane"):
            # A custom pane's anchor only records the launch spec of its pinned process,
            # and its name is the registry entry and the tab label (#3137).
            result.extend(("anchor", "rename"))
            if record.adapter in ("herdr", "herdr-pane"):
                # This list names the record's interface (#3137), not what the edition
                # reporting it can run: replace is Rust-only, and this edition still
                # refuses it by name (_RUST_ONLY). An adopted or relayed pane has no
                # same-pane reuse to build on, so neither lists it.
                result.append("replace")
        elif record.adapter == "herdr-relay":
            result.append("anchor")
        # An adopted agent becomes revivable once a launch spec records what it runs.
        if record.mode == "interactive" and (
                record.adapter in ("herdr", "herdr-pane", "herdr-relay")
                or record.adapter == "herdr-foreign" and record.launch_spec is not None):
            result.append("revive")
        return result

    def start_session(self, name: str, *, cwd: str, mode: str = "interactive",
                      backend: str = "herdr", harness: str = "codex", model: str | None = None,
                      reasoning_effort: str | None = None,
                      resume: str | None = None, harness_args: Sequence[str] = (),
                      environment: Sequence[str] = (), brief: str | None = None,
                      purpose: str | None = None,
                      workspace_id: str | None = None, startup_timeout: float = 30.0,
                      ready_timeout: float = 900.0, working_timeout: float = 30.0,
                      max_attempts: int = 3, slot: str | None = None,
                      slot_isolation: str | None = None,
                      slot_project: str | None = None, slot_checkout_alias: str | None = None,
                      profile: str | None = None,
                      deliver_while_working: bool = False) -> dict[str, object]:
        """Create a native interactive terminal or a persistent headless runner."""
        _name(name)
        # Both modes: the interactive start rechecks under its lock,
        # and the headless one below does the same.
        self._refuse_reserved_name(name, "start")
        if profile is not None and re.fullmatch(r"[a-z][a-z0-9-]{0,31}", profile) is None:
            raise AgentDeliveryError("invalid launch profile name")
        if mode == "interactive":
            if backend != "herdr":
                raise AgentDeliveryError("interactive sessions require Herdr; tmux supports headless runners")
            return super().start(
                name, cwd=cwd, harness=harness, model=model,
                reasoning_effort=reasoning_effort, resume=resume,
                harness_args=harness_args, environment=environment, brief=brief,
                purpose=purpose,
                workspace_id=workspace_id, startup_timeout=startup_timeout,
                ready_timeout=ready_timeout, working_timeout=working_timeout,
                max_attempts=max_attempts, slot=slot, slot_isolation=slot_isolation,
                slot_project=slot_project, slot_checkout_alias=slot_checkout_alias,
                profile=profile, deliver_while_working=deliver_while_working,
            )
        # The pristine brief, as the interactive start judges it: an
        # orientation above blank work isn't blank (owner 358 review).
        if brief is not None and not brief.strip(orientation.RUST_WHITESPACE):
            raise AgentDeliveryError("brief must not be empty or blank (white space only)")
        if deliver_while_working:
            raise AgentDeliveryError("--deliver-while-working applies to interactive sessions only")
        if slot is not None:
            raise AgentDeliveryError(
                "--slot for a headless lane needs the Rust edition (#3328 headless-slot-box): "
                "this edition's headless mode is the turn-runner (adapter=turn-runner, its "
                "Codex included), which has no wrapper to box "
                "a harness child for. Its interactive Herdr sessions take a slot here"
            )
        if mode != "headless" or backend not in ("herdr", "tmux") or harness not in ("codex", "agy", "muse"):
            raise AgentDeliveryError(
                "headless sessions support codex/agy/muse with herdr/tmux"
                + _TURN_RUNNER_BOUNDARY)
        if resume is not None or workspace_id is not None or environment:
            raise AgentDeliveryError(
                "headless start does not accept resume, workspace-id, or environment"
                + _TURN_RUNNER_BOUNDARY
            )
        if isinstance(harness_args, (str, bytes)) or any(
            not isinstance(item, str) or not item or "\0" in item
            for item in harness_args
        ):
            raise AgentDeliveryError("headless harness arguments must be nonempty and contain no NUL")
        if harness != "muse" and harness_args:
            raise AgentDeliveryError(
                "headless harness arguments currently apply only to Muse"
                + _TURN_RUNNER_BOUNDARY)
        if harness != "muse" and reasoning_effort is not None:
            raise AgentDeliveryError(
                f"headless {harness} does not support reasoning_effort"
                + _TURN_RUNNER_BOUNDARY
            )
        if harness == "muse":
            validate_structured_harness_argument_conflicts(
                harness, list(harness_args), label="Muse headless launch",
                structured_model=model is not None,
                structured_effort=reasoning_effort is not None,
            )
        arguments = (*reasoning_arguments(harness, reasoning_effort), *harness_args)
        if harness == "muse":
            validate_muse_headless_arguments(list(arguments))
        root = str(Path(cwd).expanduser().resolve())
        if not Path(root).is_dir():
            raise AgentDeliveryError(f"cwd is not a directory: {root}")
        # #3015: an unlocked cap preflight before any further launch
        # effects; the authoritative check runs under the cap lock below.
        self._check_direct_report_cap(name)
        _req_registry, _req_profile, _req_profiles = required_env_for_launch(root, self.registry, profile)
        check_required_env(harness, effective_environment(()),
                           registry_required=_req_registry, profile=_req_profile, profiles=_req_profiles)
        with self._lock(name):
            with self._identity_transaction():
                self._refuse_reserved_name(name, "headless start")
                directory = self._directory(name)
                if os.path.lexists(directory):
                    raise AgentDeliveryError(f"agent {name!r} already registered; stop it before reusing the name")
                # #3015: lifecycle, then identity, then the cap leaf;
                # dropped after the first save, before the worker and brief.
                with self._direct_reports_lock():
                    direct_report_warnings = self._check_direct_report_cap(name)
                    self._create_agent_directory(directory)
                    record = AgentRecord(name, uuid.uuid4().hex, harness, root, time.time(), model=model,
                        profile=profile, reasoning_effort=reasoning_effort, user_args=list(harness_args),
                        adapter="turn-runner", mode=mode, backend=backend, runtime_home=str(directory / "runtime"))
                    if purpose is not None:
                        purpose = validated_purpose(purpose)
                    resolved_purpose = resolve_purpose(purpose, None, brief)
                    if resolved_purpose is not None:
                        record.set_purpose(resolved_purpose)
                    # The marker rides the first save under the cap leaf,
                    # as an interactive start's does.
                    self._stamp_unowned_start(record)
                    self._save(record)
                # Owner 358: a turn-runner start is always a fresh
                # conversation (resume refuses above), so a brief
                # carries the orientation once. It's composed after
                # the purpose and cap read the pristine brief, and a
                # single-line slash brief travels bare with the
                # orientation as the next turn in the same start RPC:
                # the worker queues both before it launches anything,
                # so a queueing failure can't leave a live worker
                # recorded as a failed launch. A start with no brief
                # sends nothing here either, because an orientation
                # alone would run a turn nobody asked for.
                # herdr-subagents reaches the worker directly and
                # stays untaught; it has no registry to resolve a
                # manager or verdict words from.
                taught = None if brief is None else self._start_orientation(name)
                slash = taught is not None and brief is not None and orientation.slash_brief(brief)
                try:
                    response = self._worker(record, "start", cwd=root, harness=harness,
                                            model=model, backend=backend,
                                            brief=brief if taught is None or slash or brief is None
                                            else orientation.with_brief(taught, brief),
                                            follow_up=taught if slash else None,
                                            harness_args=list(arguments))
                    self._sync_worker_record(record, response, save=False)
                    if record.session_value is not None:
                        session_agent = record.session_agent or record.harness
                        session = record.session_value
                        owner = self._identity_owner(session_agent, session, exclude=name)
                        if owner is not None:
                            try:
                                self._worker(record, "stop")
                            except HerdrRunError as stop_error:
                                detail = f"; could not stop the conflicting new runtime: {stop_error}"
                            else:
                                detail = "; stopped the conflicting new runtime"
                            # The sync filled the top field too (#1603
                            # agentctl-orphaned-harness): the failed record
                            # binds the owner's session in no form.
                            _clear_session_selectors_naming(record, session_agent, session)
                            raise AgentDeliveryError(
                                f"native session is already registered as {owner.name!r}{detail}"
                            )
                    # The identity check runs after both turns stand,
                    # which is harmless: a conflict stops the worker,
                    # and only Muse preassigns a session id at all.
                    record.lifecycle = "running"
                    self._save(record)
                except (HerdrRunError, OSError, ValueError) as exc:
                    record.lifecycle, record.error = "launch_failed", str(exc)
                    self._save(record)
                    raise
            result = self.status(name)
            self._publish_direct_report_warnings(result, direct_report_warnings)
            return result

    def _sync_worker_record(
        self, record: AgentRecord, response: dict[str, object], *, save: bool = True,
    ) -> None:
        value = response.get("record")
        if isinstance(value, dict):
            runtime = as_mapping(value, "runtime record")
            record.mode = "interactive" if runtime.get("mode") == "tui" else "headless"
            record.backend = str(runtime.get("backend", record.backend))
            session = runtime.get("session_id")
            if isinstance(session, str) and (not session or "\0" in session):
                raise AgentDeliveryError("worker reported an invalid native session identity")
            record.session_value = session if isinstance(session, str) else None
            record.session_agent = record.harness if record.session_value is not None else None
            record.native_session = (None if record.session_value is None
                                     else _native_session(record.harness, record.session_value, "observed"))
            # The worker is authoritative for a turn conversation
            # (#1603 agentctl-orphaned-harness), at start, reset,
            # repair and migrate alike: a copy of another one in any
            # selector does not survive to veto it or make the record
            # unloadable, and no pin is invented for the worker's
            # observed session.
            if record.resume not in (None, record.session_value):
                record.resume = None
            if record.goal_session_id not in (None, record.session_value):
                record.goal_session_id = None
            spec = record.launch_spec
            if spec is not None and _spec_native_session(record) not in (
                    None, record.session_value):
                spec["native_session"] = None
            pane = runtime.get("presentation_pane")
            record.pane_id = pane if isinstance(pane, str) else None
        if save:
            self._save(record)

    def status(self, name: str, *, show_argv: bool = False,
               children: int | None = None,
               deadline: float | None = None,
               timeout: float = LIST_PROBE_TIMEOUT) -> dict[str, object]:
        """Distinguish saved lifecycle, runtime liveness, and supported operations."""
        record = self._load(name)
        result = self._status_record(
            record, show_argv=show_argv, children=children,
            deadline=deadline, timeout=timeout)
        # As in the base status (#2987 owner-principal-marker): the
        # designated coordinator names its principal, display only.
        if self._designated_name(self._ordering_documents()) == name:
            result["owner_principal"] = "owner"
        # As in the base status: flag a live lane with no native session (#948).
        if (record.lifecycle == "running"
                and record.harness in ("muse", "codex")
                and result.get("native_session") is None):
            result["native_session_missing"] = True
        # As in the base status: report launch-profile drift (#1023).
        if (drift := self._profile_drift(record)) is not None:
            result["profile_drift"] = drift
        self._add_dead_native_recovery(record, result)
        return result

    def _status_record(self, record: AgentRecord, *, show_argv: bool = False,
                       children: int | None = None,
                       deadline: float | None = None,
                       timeout: float = LIST_PROBE_TIMEOUT) -> dict[str, object]:
        if record.adapter in ("herdr", "herdr-pane", "herdr-foreign", "herdr-relay"):
            result = super()._status_record(
                record, show_argv=show_argv, children=children,
                deadline=deadline, timeout=timeout)
        else:
            result = record.to_document()
            if not show_argv:
                result = launch_spec.redact_document(result)
            try:
                response = self._worker(record, "status")
                result["runtime"] = response.get("result")
                runtime_record = response.get("record")
                if isinstance(runtime_record, dict):
                    live_session = runtime_record.get("session_id")
                    if isinstance(live_session, str):
                        result["session_value"] = live_session
                    live_pane = runtime_record.get("presentation_pane")
                    if isinstance(live_pane, str):
                        result["pane_id"] = live_pane
                result["probe_error"] = None
            except (HerdrRunError, OSError, ValueError) as exc:
                result.update(probe_error=str(exc), agent_status="unknown")
            # Every status-shaped row carries the nesting count, a
            # turn-runner's included, as its no-probe row already did.
            result["children_count"] = (
                self._children_count(record.name) if children is None else children)
        result["capabilities"] = self._capabilities(record)
        return result

    def send_session(self, name: str, text: str, *, message_id: str | None = None,
                     supersede_key: str | None = None,
                     model: str | None = None, **options: object) -> dict[str, object]:
        """Submit to the selected adapter without reusing another generation's name."""
        record = self._load(name)
        if record.adapter in ("herdr", "herdr-pane", "herdr-foreign", "herdr-relay"):
            if model is not None:
                raise AgentDeliveryError("per-turn model overrides require a headless session")
            # A prompt too large to type is refused, a long one warned about (#705).
            warning = agent.prompt_size_check(text)
            if warning is not None:
                print(f"agentctl send: {warning}", file=sys.stderr)
            if options.pop("queue_only", False):
                result = super().queue_only(name, text, message_id=message_id, supersede_key=supersede_key, expected_token=record.token).document()
            else:
                result = super().send(name, text, message_id=message_id, supersede_key=supersede_key, expected_token=record.token, **options).document()
            # Name the recipient generation the send was addressed to (#2874):
            # the resolved record agent (never a typed alias), the marker
            # only, never the raw token. The field set is the shared
            # delivered document both editions emit.
            result["agent"] = record.name
            result["recipient"] = {
                "agent": record.name,
                "pane": record.pane_id,
                "token": agent.token_marker(record.token),
            }
            if result.get("pane") is None and record.pane_id:
                result["pane"] = record.pane_id
            if result.get("outcome") != "delivered" and result.get("message_id"):
                # Old spelling, as every agentctl-printed exact
                # command keeps it; see the guide.
                result["receipt"] = (
                    f"agentctl receipt {record.name} {result['message_id']}")
            return result
        if message_id is not None:
            raise AgentDeliveryError("headless requests use monotonically numbered turns; message-id is interactive-only")
        if supersede_key is not None:
            raise AgentDeliveryError("supersede-key applies to interactive agents in this edition")
        with self._lock(name):
            current = self._load(name)
            self._assert_relay_sender_current()
            if current.token != record.token:
                raise AgentDeliveryError("session was replaced before submission")
            self._require_automation(current)
            return self._worker(current, "send", text=text, model=model)

    def read_session(self, name: str, *, lines: int = 500, output: str = "tail",
                     since_turn: int | None = None) -> str:
        """Read a terminal snapshot or an explicitly selected transcript boundary."""
        if since_turn is not None and output != "since_turn":
            raise AgentDeliveryError("since-turn requires --output since_turn")
        if output == "since_turn" and since_turn is None:
            raise AgentDeliveryError("--output since_turn requires since-turn")
        with self._lock(name):
            record = self._load(name)
            if record.adapter in ("herdr", "herdr-pane", "herdr-foreign", "herdr-relay"):
                if output not in ("tail", "all") or since_turn is not None:
                    raise AgentDeliveryError("interactive terminals expose snapshots, not final-answer boundaries")
                self._checked(record)
                text = agent.read(self.client, record.target(), lines=lines)
                agent._atomic_json(str(self._directory(name) / "output.json"),
                    {"text": text, "captured_at": time.time(), "pane_id": record.pane_id})
                return text
            response = self._worker(record, "read", mode=output,
                since_turn=since_turn, tail=lines if output == "tail" else None)
            result = as_mapping(response["result"], "read result")
            return str(result.get("text", result.get("output", "")))

    def prompts(self, name: str, *, option: int | None = None,
                text: str | None = None, answering: bool = False,
                replace_draft: bool = False,
                confirm_dangerous: bool = False) -> dict[str, object]:
        """Reveal for inspection or answer under the session and pane input locks."""
        from agentctl.harness_tui import harness_tui
        from agentctl.tui_prompts import answer, inspect_question

        with self._lock(name):
            record = self._load(name)
            self._checked(record, enforce_policy=True)
            adapter = harness_tui(record.harness)
            if adapter is None:
                raise AgentDeliveryError(f"{record.harness} has no supported TUI question adapter")
            guard = _WorkspaceClient(self.client, record)
            assert record.pane_id is not None
            if answering:
                self._require_automation(record)
            # Inspection may reveal a form, so it shares the exact-pane input lock too.
            lock, pane, _info = agent._lock_resolved_target(self.client, record.target())
            try:
                terminal = guard._guarded()
                if not answering:
                    return asdict(inspect_question(terminal, pane, adapter, verify=guard.verify_recipient))
                return answer(terminal, pane, adapter, option=option, text=text, replace_draft=replace_draft,
                              confirm_dangerous=confirm_dangerous,
                              verify=guard.verify_recipient)
            finally:
                lock.close()

    def stop(
        self, name: str, *, expected_token: str | None = None,
        recover_legacy_adoption: bool = False,
        expected_record_sha256: str | None = None,
        retire_dead_adoption: bool = False,
        retire_dead_native: bool = False,
        discard_queued_input: bool = False,
        keep_slot: bool = False,
    ) -> dict[str, object]:
        """Retire a runtime, then archive its canonical identity and artifacts."""
        if retire_dead_native and (retire_dead_adoption or recover_legacy_adoption):
            raise AgentDeliveryError(
                "--retire-dead-native excludes --retire-dead-adoption and --recover-legacy-adoption"
            )
        if retire_dead_adoption and recover_legacy_adoption:
            raise AgentDeliveryError(
                "--retire-dead-adoption and --recover-legacy-adoption are mutually exclusive"
            )
        record = self._load_expected(name, expected_token)
        if record.adapter in ("herdr", "herdr-pane", "herdr-foreign", "herdr-relay"):
            return self._stop(
                name, expected_token=record.token,
                recover_legacy_adoption=recover_legacy_adoption,
                expected_record_sha256=expected_record_sha256,
                expected_token_explicit=expected_token is not None,
                retire_dead_adoption=retire_dead_adoption,
                retire_dead_native=retire_dead_native,
                discard_queued_input=discard_queued_input,
                keep_slot=keep_slot,
            )
        if keep_slot:
            raise AgentDeliveryError(
                "--keep-slot applies only to interactive herdr records in this edition, "
                "whose stop the slot gate covers; a slotted headless lane is the Rust "
                "edition's (#3328), and this runtime's stop never consults wrkslots, so "
                "there is no slot judgement to set aside"
            )
        if retire_dead_native:
            raise AgentDeliveryError(
                "dead-native retirement is supported only for interactive herdr records"
            )
        if retire_dead_adoption:
            raise AgentDeliveryError(
                "dead-adoption retirement is supported only for interactive herdr-foreign records"
            )
        if recover_legacy_adoption or expected_record_sha256 is not None:
            raise AgentDeliveryError(
                "legacy adoption recovery is supported only for interactive herdr-foreign records"
            )
        with self._lock(name):
            current = self._load(name)
            if current.token != record.token:
                raise AgentDeliveryError("session was replaced before stop")
            # A turn-runner lane can hold reports or a grant like any
            # other, and this route archives it just as finally.
            self._refuse_coordinated_lifecycle("stop", current)
            self._refuse_journal_pin("stop", current.name)
            result = self._worker(current, "stop")
            current.lifecycle = "stopped"
            self._save(current)
            archive = self.registry / "archive"
            archive.mkdir(mode=0o700, exist_ok=True)
            agent._validate_private_directory(str(archive), "agent archive")
            destination = archive / f"{name}-{current.token}"
            source = self._directory(name)
            self._move_to_archive(name, destination, archive)
            return {"name": name, "archive": str(destination),
                "runtime": _relocate_receipt_paths(result, source, destination)}

    def pause(self, name: str, *, paused: bool = True) -> dict[str, object]:
        """Hand off input after in-flight work; preserve the running conversation."""
        with self._lock(name):
            record = self._load(name)
            # The base pause's one exception stands here too, since
            # this override is the CLI's: an explicit resume beside
            # a proved handoff pin alone, judged before the worker is
            # told anything.
            handoff = not paused and self._only_handoff_pin(record.name, record.token)
            if not handoff:
                self._refuse_pinned_record("pause", record)
            if record.adapter == "turn-runner":
                self._worker(record, "pause" if paused else "resume")
            record.paused = paused
            if handoff:
                self._save_as_owner(record)
            else:
                self._save(record)
            return {"name": name, "token": record.token, "paused": paused}

    def _refuse_rust_only_repair(self, name: str) -> None:
        """Name the Rust-only record class before the loader refuses it (#2791).

        This edition has no harness-wrapper record, viewer proof, or ensure
        path, so its loader calls that adapter unsupported. A repair of one
        is a named Rust-only refusal instead. Anything unreadable falls
        through to the ordinary load, which reports it in its own words.
        """
        try:
            path = self._directory(self._resolve_alias(name)) / "agent.json"
            value = agent._read_queue_json(str(path), "agent record", require_private=True)
        except Exception:
            return
        if not isinstance(value, dict):
            return
        adapter = value.get("adapter")
        if adapter is None and isinstance(value.get("launch"), dict):
            adapter = value["launch"].get("adapter")
        if adapter == "harness-wrapper":
            raise AgentDeliveryError(
                "repair of a headless harness-wrapper record is implemented only by the "
                "Rust edition of agentctl; run it with the Rust agentctl "
                "(for example DAGRUN_ENGINE=rust). This edition's headless mode is "
                "the turn-runner (adapter=turn-runner), its Codex included, and its "
                "loader refuses a wrapper record to any command that names one; "
                "registry scans, doctor and the session census still read them")

    def runtime_operation(self, name: str, action: str, **options: object) -> dict[str, object]:
        """Run a headless capability under the same canonical lifecycle lock."""
        with self._lock(name):
            if action == "repair":
                self._refuse_rust_only_repair(name)
            record = self._load(name)
            self._refuse_pinned_record(action, record)
            if record.adapter != "turn-runner":
                raise AgentDeliveryError(f"{action} requires a persistent turn-runner session")
            self._require_automation(record)
            result = self._worker(record, action, **options)
            self._sync_worker_record(record, result)
            return result

    def wait(self, name: str, *, timeout: float = 900.0, **options: object) -> dict[str, object]:
        """Wait for readiness of one pinned generation, without claiming goal completion."""
        if not math.isfinite(timeout) or not 0 <= timeout <= 31_536_000:
            raise AgentDeliveryError("wait timeout must be finite and between 0 and 31536000 seconds")
        initial = self._load(name)
        if initial.adapter in ("herdr", "herdr-pane", "herdr-foreign", "herdr-relay"):
            return super().wait(name, timeout=timeout, expected_token=initial.token, **options)  # type: ignore[arg-type]
        deadline = time.monotonic() + timeout
        while True:
            with self._lock(name):
                record = self._load_expected(name, initial.token)
                result = self._status_record(record)
                runtime = result.get("runtime")
                if isinstance(runtime, dict):
                    values = runtime.get("agents")
                    if isinstance(values, list) and len(values) == 1 and isinstance(values[0], dict):
                        status = values[0].get("status")
                        runner_alive = values[0].get("runner_alive")
                        if runner_alive is False:
                            raise AgentDeliveryError("worker runner is not alive; inspect status before restarting")
                        if runner_alive is not True:
                            raise AgentDeliveryError("cannot confirm worker runner liveness; inspect status")
                        if status == "idle" and values[0].get("pending", 0) == 0:
                            return result
                        if status in ("dead", "stopped", "blocked", "error"):
                            raise AgentDeliveryError(f"worker requires attention: {status}")
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise AgentDeliveryError("timed out waiting for worker readiness")
            time.sleep(min(0.25, remaining))

    def attach(self, name: str, *, expected_token: str | None = None) -> dict[str, object]:
        """Focus a verified Herdr tab or attach the current terminal to an exact tmux window."""
        initial = self._load_expected(name, expected_token)
        if initial.adapter in ("herdr", "herdr-pane", "herdr-foreign", "herdr-relay"):
            return super().attach(name, expected_token=initial.token)
        attach_command: list[str] | None = None
        with self._lock(name):
            record = self._load_expected(name, initial.token)
            response = self._worker(record, "status")
            runtime = as_mapping(response["record"], "worker identity")
            target = str(runtime.get("tmux_target", ""))
            if record.backend == "herdr":
                pane = runtime.get("presentation_pane")
                if not isinstance(pane, str) or not pane:
                    raise AgentDeliveryError("worker has no confirmed Herdr pane; use repair")
                panes = [entry for entry in self.client.panes() if entry.pane_id == pane]
                if len(panes) != 1 or panes[0].tab_id != target:
                    raise AgentDeliveryError("worker presentation pane no longer belongs to its recorded tab; use repair")
                self.client.focus_tab(panes[0].tab_id)
                focused = "tab"
            else:
                if not target or ":" not in target:
                    raise AgentDeliveryError("worker has no confirmed tmux target")
                session, window = target.split(":", 1)
                exact = "=" + session + ":=" + window
                completed = _bounded_control_command(["tmux", "display-message", "-p", "-t", exact, "#{window_id}"])
                window_id = completed.stdout.strip()
                if completed.returncode or not window_id.startswith("@") or not window_id[1:].isdigit():
                    raise AgentDeliveryError("worker tmux window is missing or ambiguous; use repair")
                # Resolve to a server-assigned window ID before focusing or attaching.
                # IDs are not reused while the server lives, unlike user-supplied names.
                if os.environ.get("TMUX"):
                    completed = _bounded_control_command(["tmux", "select-window", "-t", window_id])
                    if completed.returncode:
                        raise AgentDeliveryError(completed.stderr.strip())
                else:
                    if not sys.stdin.isatty() or not sys.stdout.isatty():
                        raise AgentDeliveryError("tmux attach requires an interactive terminal; inspect with agentctl read")
                    attach_command = ["tmux", "attach-session", "-t", window_id]
                focused = "window"
            result: dict[str, object] = {"name": name, "backend": record.backend,
                "target": target, "focused": focused, "paused": record.paused}
        # User attachment can last indefinitely. It must not monopolize lifecycle
        # ownership and prevent another controller from stopping or messaging it.
        if attach_command is not None:
            completed_attach = subprocess.run(attach_command, check=False)
            if completed_attach.returncode:
                raise AgentDeliveryError(f"tmux attachment failed with exit {completed_attach.returncode}")
        return result


def _relocate_receipt_paths(value: object, source: Path, destination: Path) -> object:
    """Keep path receipts truthful when the containing canonical directory moves."""
    if isinstance(value, dict):
        result: dict[str, object] = {}
        for key, item in value.items():
            if not isinstance(key, str):
                continue
            if key in ("archived_to", "state_path", "runtime_home") and isinstance(item, str):
                try:
                    relative = Path(item).relative_to(source)
                except ValueError:
                    result[key] = item
                else:
                    result[key] = str(destination / relative)
            else:
                result[key] = _relocate_receipt_paths(item, source, destination)
        return result
    if isinstance(value, list):
        return [_relocate_receipt_paths(item, source, destination) for item in value]
    return value
