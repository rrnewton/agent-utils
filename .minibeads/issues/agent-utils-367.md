---
title: 'python-minimum-failures: tests that fail on Python 3.10, the declared minimum'
status: open
priority: 2
issue_type: bug
assignee: cl-opus-farm-ops
labels:
- validation
created_at: 2026-10-19T09:35:56.223051728+00:00
updated_at: 2026-12-27T17:51:37.783852057+00:00
closed_at: 2026-10-20T23:11:07.335957407+00:00
---

# Description

[GPT-6] Owner cl-opus-farm-ops, for cx-farm-ops. Follow-up pull request planned as (python-minimum-failures) after the generic worker release. Add its link here when opened. Repair the fixtures that invoke sudo, preserving the refusal in production and in tests. Address the other failures and rerun all 28 shards on Python 3.10. Keep the assertions, deadlines and coverage intact.

On December 27, 2026 the [Ubuntu 24.04 comparison run](https://github.com/rrnewton/agent-utils/actions/runs/52138205527) had 191 distinct pytest failure IDs. [Main with only the syntax repair](https://github.com/rrnewton/agent-utils/actions/runs/52138732881) had 199. Comparing the full FAILED lines up to the error separator, including spaces inside parameters, found no new failures. This measures the two comparison runs, not a pass on the latest branch. The Python 3.10 group is still red.

The groups below use the first observed error or symptom where the cause remains open. Of 58 failures showing privileged-exec-refused in the assertion or traceback, 43 show it in the summary alone. For the nested Git metadata case, check immediate inode reuse after replacing a directory with a file. The existing check compares device and inode but accepts both kinds.

## Failures shared by both runs (191)

### The privilege guard refused sudo before the expected operation (58)

- `wrkslots/tests/test_census_threads.py::test_a_thread_that_executes_after_the_snapshot_is_followed[same-uid]`
- `wrkslots/tests/test_cli.py::test_a_passed_deadline_starts_nothing`
- `wrkslots/tests/test_cli.py::test_check_sudo_deadline_kills_a_hung_probe`
- `wrkslots/tests/test_cli.py::test_enter_in_place_runs_the_root_steps_in_the_callers_scope`
- `wrkslots/tests/test_cli.py::test_entry_compares_the_masks_again_from_the_spec_it_writes`
- `wrkslots/tests/test_cli.py::test_entry_refuses_a_writable_set_other_than_the_reported_one`
- `wrkslots/tests/test_cli.py::test_in_scope_print_reports_the_private_binds_the_entry_will_create`
- `wrkslots/tests/test_cli.py::test_isolated_policy_reports_its_masks_and_the_entry_carries_them`
- `wrkslots/tests/test_lifecycle.py::test_absent_validate_process_and_systemd_checks_fail_closed`
- `wrkslots/tests/test_lifecycle.py::test_batch_census_validation_filesystem_outside_hardlink_mapping`
- `wrkslots/tests/test_lifecycle.py::test_batch_maps_filter_preserves_large_inode_strings_and_read_errors`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_batch_accepts_exact_validation_removal_proof`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_checkout_recovers_each_durable_crash_boundary[after-ownerless-validate-exclusion-directory]`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_checkout_recovers_each_durable_crash_boundary[after-ownerless-validate-exclusion-move]`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_checkout_recovers_each_durable_crash_boundary[after-ownerless-validate-exclusion-seal]`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_checkout_recovers_each_durable_crash_boundary[after-ownerless-validate-journal]`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_checkout_recovers_each_durable_crash_boundary[after-ownerless-validate-path-fence-before-journal]`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_checkout_recovers_each_durable_crash_boundary[after-ownerless-validate-path-fence]`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_checkout_recovers_each_durable_crash_boundary[after-ownerless-validate-removal-event]`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_checkout_recovers_each_durable_crash_boundary[after-ownerless-validate-remove]`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_checkout_recovers_each_durable_crash_boundary[after-ownerless-validate-removing]`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_detects_pre_exclusion_same_uid_holder_and_rolls_back`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_rebinds_external_proof_after_exclusion_census[external-bytes-service-result changed bytes]`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_rebinds_external_proof_after_exclusion_census[external-inode-scorecard-handoff regular-file identity changed]`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_recovery_refuses_exclusion_identity_tampering[guard-identity]`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_recovery_refuses_exclusion_identity_tampering[source-alias]`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_refuses_disappearance_after_final_check`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_refuses_fenced_replacement_after_final_check`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_refuses_replacement_after_final_check`
- `wrkslots/tests/test_lifecycle.py::test_missing_path_census_discards_attempt_before_complete_reobservation[privileged]`
- `wrkslots/tests/test_lifecycle.py::test_missing_path_census_preserves_shared_attempt_budgets[input-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_missing_path_census_preserves_shared_attempt_budgets[time-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_missing_path_census_refuses_after_three_complete_attempts[privileged]`
- `wrkslots/tests/test_lifecycle.py::test_ownerless_validate_batch_removes_terminal_frozen_checkout`
- `wrkslots/tests/test_lifecycle.py::test_privileged_census_enforces_one_operation_wide_budget`
- `wrkslots/tests/test_lifecycle.py::test_process_census_live_protected_identity_reaches_trusted_readers[clear-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_live_protected_identity_reaches_trusted_readers[clear-same-uid]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_live_protected_identity_reaches_trusted_readers[in-use-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_live_protected_identity_reaches_trusted_readers[in-use-same-uid]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_live_protected_identity_reaches_trusted_readers[untrusted-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_live_protected_identity_reaches_trusted_readers[untrusted-same-uid]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_preflight_keeps_vanished_identity_in_every_observer[clear-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_preflight_keeps_vanished_identity_in_every_observer[clear-same-uid]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_preflight_keeps_vanished_identity_in_every_observer[live-link-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_preflight_keeps_vanished_identity_in_every_observer[live-link-same-uid]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_preflight_keeps_vanished_identity_in_every_observer[live-mount-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_preflight_keeps_vanished_identity_in_every_observer[live-mount-same-uid]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_preflight_keeps_vanished_identity_in_every_observer[mixed-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_preflight_keeps_vanished_identity_in_every_observer[mixed-same-uid]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_preflight_keeps_vanished_identity_in_every_observer[stale-link-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_preflight_keeps_vanished_identity_in_every_observer[stale-link-same-uid]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_preflight_keeps_vanished_identity_in_every_observer[stale-map-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_preflight_keeps_vanished_identity_in_every_observer[stale-map-same-uid]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_preflight_keeps_vanished_identity_in_every_observer[stale-mount-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_process_census_preflight_keeps_vanished_identity_in_every_observer[stale-mount-same-uid]`
- `wrkslots/tests/test_lifecycle.py::test_process_path_census_reports_a_live_user_while_unrelated_processes_exit_during_it`
- `wrkslots/tests/test_lifecycle.py::test_result_recorded_frozen_checkout_is_removed_by_batch`
- `wrkslots/tests/test_lifecycle.py::test_result_recorded_frozen_removal_refuses_each_unproven_gate[result-changed-at-final-census]`

### The runner denied writes to /proc/self/setgroups (38)

- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_checks_borrowed_storage_again_once_the_repositories_are_kept[external-bind]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_checks_borrowed_storage_again_once_the_repositories_are_kept[retained-bind]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_checks_borrowed_storage_again_once_the_repositories_are_kept[retained-link]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_keeps_salvage_archives_only_where_they_outlive_the_registration[administration]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_keeps_salvage_archives_only_where_they_outlive_the_registration[outside]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_a_mount_below_the_administrative_directory[modules]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_a_mount_below_the_administrative_directory[no-modules]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_a_mount_below_the_administrative_directory[objects-alias]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_a_mount_made_after_the_census`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_a_mount_made_once_the_repositories_are_kept`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_a_rescue_remote_bound_from_the_administration[objects]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_a_rescue_remote_bound_from_the_administration[repository]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_a_retained_store_moved_once_the_repositories_are_kept[bind-from-administration]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_a_retained_store_moved_once_the_repositories_are_kept[link-into-administration]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_a_retained_store_moved_once_the_repositories_are_kept[link-outside]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_borrowed_storage_on_any_overlay[administration-lower]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_borrowed_storage_on_any_overlay[administration-upper]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_borrowed_storage_on_any_overlay[outside]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_borrowed_storage_on_any_overlay[rebound-upper]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_borrowed_storage_reaching_the_administration[administration-bind]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_borrowed_storage_reaching_the_administration[directory-bind]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_borrowed_storage_reaching_the_administration[file-bind]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_borrowed_storage_reaching_the_administration[link]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_borrowed_storage_reaching_the_administration[subdirectory-bind]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_keeping_repositories_where_the_administration_shows[bind]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_keeping_repositories_where_the_administration_shows[symbolic-link]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_salvage_archives_on_any_overlay[outside]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_refuses_salvage_archives_on_any_overlay[rebound-into-administration]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_retains_repositories_borrowing_through_an_outside_bind_mount`
- `wrkslots/tests/test_sandbox_root_spec.py::test_fd_mounts_survive_source_and_target_swaps`
- `wrkslots/tests/test_sandbox_root_spec.py::test_strict_bind_with_a_stale_mount_id_is_refused`
- `wrkslots/tests/test_sandbox_root_spec.py::test_strict_build_binds_under_box_tmp_and_confirms_masks`
- `wrkslots/tests/test_sandbox_root_spec.py::test_strict_build_reads_the_mount_table_a_constant_number_of_times`
- `wrkslots/tests/test_sandbox_root_spec.py::test_strict_build_with_roots_below_a_covered_home`
- `wrkslots/tests/test_sandbox_root_spec.py::test_strict_fd_build_view_in_a_user_namespace`
- `wrkslots/tests/test_sandbox_root_spec.py::test_strict_mask_symlink_is_refused`
- `wrkslots/tests/test_sandbox_root_spec.py::test_strict_noatime_remount_and_recursive_nosuid_in_a_user_namespace`
- `wrkslots/tests/test_sandbox_root_spec.py::test_strict_verification_uses_pinned_bind_records`

### Frozen slot cleanup or journal recovery did not reach the expected step (20)

- `wrkslots/tests/test_lifecycle.py::test_direct_frozen_recovery_preserves_proofless_legacy_schemas[1]`
- `wrkslots/tests/test_lifecycle.py::test_direct_frozen_recovery_preserves_proofless_legacy_schemas[2]`
- `wrkslots/tests/test_lifecycle.py::test_direct_frozen_recovery_preserves_proofless_legacy_schemas[3]`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_batch_closes_operation_owned_fds_before_censuses`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_excludes_late_same_uid_checkout_entry`
- `wrkslots/tests/test_lifecycle.py::test_frozen_validate_sealed_guard_fd_cannot_open_late_payload`
- `wrkslots/tests/test_lifecycle.py::test_release_frozen_incomplete_removes_after_salvage[False]`
- `wrkslots/tests/test_lifecycle.py::test_release_frozen_incomplete_removes_after_salvage[True]`
- `wrkslots/tests/test_lifecycle.py::test_release_frozen_incomplete_resumes_from_its_journal[after-ownerless-validate-journal]`
- `wrkslots/tests/test_lifecycle.py::test_release_frozen_incomplete_resumes_from_its_journal[after-ownerless-validate-remove]`
- `wrkslots/tests/test_lifecycle.py::test_release_frozen_incomplete_with_submodules_on_their_remotes`
- `wrkslots/tests/test_lifecycle.py::test_result_recorded_frozen_removal_resumes_from_its_journal[after-ownerless-validate-exclusion-directory]`
- `wrkslots/tests/test_lifecycle.py::test_result_recorded_frozen_removal_resumes_from_its_journal[after-ownerless-validate-exclusion-move]`
- `wrkslots/tests/test_lifecycle.py::test_result_recorded_frozen_removal_resumes_from_its_journal[after-ownerless-validate-exclusion-seal]`
- `wrkslots/tests/test_lifecycle.py::test_result_recorded_frozen_removal_resumes_from_its_journal[after-ownerless-validate-journal]`
- `wrkslots/tests/test_lifecycle.py::test_result_recorded_frozen_removal_resumes_from_its_journal[after-ownerless-validate-path-fence-before-journal]`
- `wrkslots/tests/test_lifecycle.py::test_result_recorded_frozen_removal_resumes_from_its_journal[after-ownerless-validate-path-fence]`
- `wrkslots/tests/test_lifecycle.py::test_result_recorded_frozen_removal_resumes_from_its_journal[after-ownerless-validate-removal-event]`
- `wrkslots/tests/test_lifecycle.py::test_result_recorded_frozen_removal_resumes_from_its_journal[after-ownerless-validate-remove]`
- `wrkslots/tests/test_lifecycle.py::test_result_recorded_frozen_removal_resumes_from_its_journal[after-ownerless-validate-removing]`

### Workflow names, pins or inventory differ from test expectations (12)

- `tests/test_ci_plan.py::test_a_pull_request_names_its_own_range`
- `tests/test_ci_plan.py::test_graph_jobs_have_history_and_locked_deps`
- `tests/test_ci_plan.py::test_msrv_shards_partition_the_workspace`
- `tests/test_ci_plan.py::test_the_runner_setup_runs_only_where_the_plan_asks_for_it`
- `tests/test_ci_plan.py::test_workflow_wiring_cannot_skip_lanes`
- `tests/test_cross_skip_accounting.py::test_hosted_lanes_that_cannot_box_declare_themselves_partial`
- `tests/test_nightly_report.py::test_the_lane_inventory_covers_the_workflows`
- `tests/test_validation_graph_contract.py::test_ci_runs_the_whole_graph_past_a_failure`
- `tests/test_validation_graph_contract.py::test_hosted_validation_checks_out_the_pinned_issue_reader_and_pins_mypy`
- `tests/test_validation_graph_contract.py::test_makefile_observers_are_an_inventory`
- `tests/test_validation_graph_contract.py::test_python_tooling_is_pinned_in_one_place`
- `tests/test_validation_graph_contract.py::test_the_minimum_python_tests_run_as_shards_that_each_report`

### Process or mount census, namespace, owner liveness or timing (12)

- `wrkslots/tests/test_dead_fuse_entry.py::test_storage_census_reports_the_dead_entry_for_its_owning_slot`
- `wrkslots/tests/test_lifecycle.py::test_missing_path_census_keeps_hard_refusals[framing-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_missing_path_census_keeps_hard_refusals[malformed-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_missing_path_census_keeps_hard_refusals[mixed-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_missing_path_census_keeps_hard_refusals[permission-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_missing_path_census_keeps_hard_refusals[permission-same-uid]`
- `wrkslots/tests/test_lifecycle.py::test_missing_path_census_keeps_hard_refusals[unknown-privileged]`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_retains_what_a_writer_holding_a_submodule_directory_makes[pidns-fd]`
- `wrkslots/tests/test_proc_status.py::test_probe_self_test_directory_is_0700_and_removed_on_every_path[rigged-failure]`
- `wrkslots/tests/test_reclaim_slot_state.py::test_remove_refuses_when_a_slow_census_spends_the_lock_budget`
- `wrkslots/tests/test_recover_abort_own.py::test_abort_without_coordinator_refuses_a_foreign_journal`
- `wrkslots/tests/test_recover_late_census_rollback.py::test_real_holder_late_census_refusal_in_recover_unfences`

### Rust encountered a non-UTF-8 environment value (exit 101) (11)

- `wrkslots/tests/test_adopt_write_rust.py::test_adopt_bound_owner_refuses_other_owner`
- `wrkslots/tests/test_audit_state_rust.py::test_audit_unregistered_cache_matches_python`
- `wrkslots/tests/test_audit_state_rust.py::test_audit_validate_unregistered_matches_python`
- `wrkslots/tests/test_create_write_rust.py::test_create_identity_matches_python`
- `wrkslots/tests/test_failed_create_journal.py::test_failed_create_step_past_matches_rust`
- `wrkslots/tests/test_hold_write_rust.py::test_hold_already_held_different_reason_refuses`
- `wrkslots/tests/test_reap_stray_rust.py::test_reap_stray_rust_apply_queues_for_mutation_locks`
- `wrkslots/tests/test_recover_ownerless_write_rust.py::test_ownerless_worktree_handoff_digest_required`
- `wrkslots/tests/test_remove_owner_pid_rust.py::test_rust_remove_by_owner_from_inside_its_slot`
- `wrkslots/tests/test_remove_write_rust.py::test_remove_liveness_alive_despite_dead_owner_refuses`
- `wrkslots/tests/test_transfer_owner_write_rust.py::test_rename_replace_refs_do_not_hide_a_commit_in_both_editions`

### Argument parsing and command help differ (10)

- `tests/test_agentctl_sessions.py::test_adv_in_a_tail_a_value_or_a_directory_never_transforms`
- `tests/test_run_agent_prompt.py::test_the_delta_residuals`
- `tests/test_wrkviz_discover_agents_rust.py::test_discover_help_and_argparse_match`
- `tests/test_wrkviz_query_list_rust.py::test_query_help_and_errors_match_python`
- `tests/test_wrkviz_query_prompts_rust.py::test_prompts_messages_errors_match_python`
- `tests/test_wrkviz_query_search_rust.py::test_search_errors_match_python`
- `tests/test_wrkviz_query_stats_rust.py::test_stats_help_and_errors_match_python`
- `tests/test_wrkviz_query_stats_rust.py::test_stats_reviewer_edges_match_python`
- `tests/test_wrkviz_userguide_rust.py::test_userguide_following_tokens_match`
- `tests/test_wrkviz_userguide_rust.py::test_userguide_invalid_subcommand_args_match`

### Configuration lock proof rejected or unexpected diagnostic (7)

- `wrkslots/tests/test_lifecycle.py::test_held_lock_variable_cannot_borrow_another_processs_lock`
- `wrkslots/tests/test_lifecycle.py::test_host_context_removal_adopts_the_lock_its_coordinator_holds`
- `wrkslots/tests/test_lifecycle.py::test_validate_complete_removal_adopts_the_configuration_lock_its_coordinator_holds`
- `wrkslots/tests/test_lifecycle.py::test_validate_complete_removal_refuses_an_unproven_held_lock[not-open-is not open in coordinator PID]`
- `wrkslots/tests/test_lifecycle.py::test_validate_complete_removal_refuses_an_unproven_held_lock[other-directory-not the configuration lock directory]`
- `wrkslots/tests/test_lifecycle.py::test_validate_complete_removal_refuses_an_unproven_held_lock[shared-holds no exclusive flock (only a shared one)]`
- `wrkslots/tests/test_lifecycle.py::test_validate_complete_removal_refuses_an_unproven_held_lock[unlocked-holds no exclusive flock]`

### Git references, metadata identity or diagnostic differs (5)

- `wrkslots/tests/test_audit_state_rust.py::test_audit_unregistered_non_checkout_matches_python`
- `wrkslots/tests/test_git_stand_in.py::test_sigterm_reaches_git_and_its_own_exit_status_comes_back`
- `wrkslots/tests/test_lifecycle.py::test_assert_judged_git_metadata_requires_the_exact_judged_directory`
- `wrkslots/tests/test_lifecycle.py::test_recover_absent_agent_row_accepts_existing_remote_ref_containing_head`
- `wrkslots/tests/test_lifecycle.py::test_write_handoff_refuses_stale_ancestor_git_marker`

### Python could not import a sibling package (4)

- `tests/test_cli.py::test_boxed_run_enforces_cpu_timeout`
- `tests/test_cli.py::test_run_default_requires_cgroups_or_flag`
- `tests/test_cli_smoke_no_optional_deps.py::test_cpuset_companion_help_starts_without_yaml`
- `tests/test_cli_smoke_no_optional_deps.py::test_missing_tomli_branches_fail_closed`

### Directory identity and recovery across boots (4)

- `wrkslots/tests/test_unit_proof_teardown.py::test_b3_a_same_name_empty_directory_is_never_taken_for_the_recorded_one`
- `wrkslots/tests/test_validate_batch_seal_ownership.py::test_cross_boot_seal_with_recorded_fs_id_recovers`
- `wrkslots/tests/test_validate_batch_seal_ownership.py::test_cross_boot_seal_with_renumbered_device_recovers`
- `wrkslots/tests/test_validate_batch_seal_ownership.py::test_private_cleanup_identity_matches_cross_boot_rules`

### Process launch, command exit or test selection differs (4)

- `tests/test_agentctl_chat_launch_rust.py::test_killing_outer_pytest_leaves_no_chat_run`
- `tests/test_cli.py::test_version_via_module`
- `tests/test_load_quarantine_mixed.py::test_mark_expression_still_asks_for_the_marked_cases`
- `tests/test_local_ci_hub.py::test_land_run_executes_under_lock`

### Admission ticket never queued (3)

- `tests/test_gate_admission.py::test_a_marked_nested_phase_from_the_host_file`
- `tests/test_gate_admission.py::test_a_marked_nested_phase_is_not_overtaken_by_a_later_rerun`
- `tests/test_gate_admission.py::test_an_owner_priority_ticket_jumps_reruns_and_ordinary_gates`

### Python source parsing errors (2)

- `tests/test_check_cli_residue.py::test_the_signal_checker_parses_contents_not_link_text`
- `tests/test_validation_graph_contract.py::test_a_browser_check_split_into_parts_runs_every_part_once`

### Recycle fixture lacks cache globs (1)

- `wrkslots/tests/test_recycle.py::test_failed_recycle_hook_recovers_after_the_fix`

## Additional control failures only (8)

- `tests/test_agent_scratch.py::test_config_locations_chain_and_links`
- `tests/test_agentctl_client_launch.py::test_custom_muse_launch_rides_out_transient_identity_looks`
- `tests/test_agentctl_client_launch.py::test_recorded_custom_process_identity_survives_atomic_executable_replacement`
- `tests/test_agentctl_client_launch.py::test_suggestion13_unknown_argv_can_verify_only_kernel_generation_or_opened_launch_image`
- `tests/test_agentctl_prompt_time.py::test_the_stamp_uses_calendar_arithmetic_under_a_leap_second_zone`
- `wrkslots/tests/test_heartbeat_foreign_journal.py::test_heartbeat_records_beside_live_absent_batch`
- `wrkslots/tests/test_lock_order.py::test_heartbeat_busy_fallback_tolerates_registry_churn_while_queueing`
- `wrkslots/tests/test_remove_readonly_trees.py::test_recovery_archives_the_real_git_midpoint`
