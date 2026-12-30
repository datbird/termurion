//! The class guard for tests that assume Windows paths (`test_tmp::no_windows_path_reaches_a_path_sink_ungated_in_tests`).
//! Pure text scanning, no crate items, so it can also be compiled by itself to list what it flags.
//!
//! The rule: in test code (an inline `#[cfg(test)] mod`, or a file named `tests.rs` or under a `tests/`
//! folder), a statement that holds a Windows path text (a drive path with `\` or `/`, a backslash UNC
//! path, `pwsh.exe`, `powershell.exe`) AND gives it to a path sink must say which OS it is for. A sink is
//! `Path::new(`, `PathBuf::from(`, `.join(`, a real file or process call, a `let` that binds the text, a
//! struct field initialised with it, or `.into()` / `.to_string()` / `String::from(` of it. The text is
//! spelled for both OSes when it is an argument of `w(..)`, `by(..)` or `by_os(..)` (only those arguments
//! are exempt, not the rest of the statement), when its statement sits in an `if IS_WINDOWS { .. }` block
//! (not its `else` arm, which is the other OS), or when the whole function opens with `if !windows_only(..)`
//! / `if !program_available(..)` as its first statement. Statements are joined
//! across lines, so a literal on its own line is seen with its sink, and a function written on one line
//! is split at its `;`. Fixture functions are scanned like tests. Test code is an inline module under
//! `#[cfg(test)]` or `#[cfg(all(test, ..))]` (other attributes and comments may sit between it and the
//! `mod`; a Windows-only cfg is skipped), and every file such a `mod x;` declares, scanned whole.
//! Known limits, by design: a path built at run time (`format!("{}:\\{}", ..)`) or read from a constant
//! is not seen, and a literal whose sink is in another function is not followed; the Unix suites fail on
//! those when they matter. A forward-slash UNC path (`//srv/share`) is not Windows text: it is also how
//! a network path is spelled on Unix, and the Unix tests hand it to the network refusals on purpose
//! (flagging it flags 17 such tests, none of them a Windows assumption).

/// Files and tests allowed on purpose, each with its reason: "file:function:reason".
pub const NEUTRAL: &[&str] = &[
    "globals.rs:badge_keys_are_bounded_at_the_write_point:the drive path is only a value text that must be refused; no file is opened with it",
    "webhost.rs:fixed_runtime_hint_is_bounded_at_the_write:the drive path is only a setting's text kept or refused; the file it writes is a TempDir toml",
    "localfs.rs:the_guard_catches_planted_probes:the drive text sits inside planted source strings the scanner reads, never a path",
    "pathnav.rs:prompt_paths_become_marks:the drive paths are strings compared in closures and handed to a pure sniffer; no disk is read",
    "util_cli.rs:path_folders_are_local:the Unix arm hands hostile network spellings to path_dirs on purpose; they must be refused, never opened",
];

/// (file, function, flagged statements allowed): tests whose Windows path text only reaches pure functions
/// (nothing read from disk or started, passing on all three OSes). The count is per function, so one more
/// flagged statement in a listed function is flagged again.
pub const TEXT_ONLY: &[(&str, &str, usize)] = &[
    ("adblock.rs", "a_hostile_list_is_bounded", 1),
    ("adblock.rs", "injection_script_carries_the_css_as_one_string", 1),
    ("ai_complete.rs", "ai_prompt_follows_iterm2", 3),
    ("ai_context.rs", "facts", 1),
    ("ai_exec.rs", "marker_output_follows_iterm2", 1),
    ("ai_hard_rules.rs", "windows_floor_round_three", 3),
    ("ai_hard_rules.rs", "windows_floor_round_two", 4),
    ("ai_hard_rules.rs", "windows_floor_survives_rewrites", 4),
    ("ai_hard_rules.rs", "windows_rules_follow_the_ruling", 2),
    ("ai_terminal.rs", "read_tools_follow_iterm2", 1),
    ("api_auth.rs", "allow_all_file_follows_python", 2),
    ("api_auth.rs", "allow_all_file_must_be_plain_and_owned", 1),
    ("api_create.rs", "custom_values_blank_every_network_path", 2),
    ("api_create.rs", "custom_values_blank_network_folders", 2),
    ("api_profile.rs", "legal_refuses_network_folders", 2),
    ("api_profile.rs", "profile_json_follows_iterm2", 1),
    ("app/browser_pages_app.rs", "a_commit_keeps_only_its_own_root", 1),
    ("app/claude_code_app.rs", "claude_questions_close_to_their_safe_answer", 1),
    ("app/claude_code_app.rs", "claude_questions_follow_iterm2", 1),
    ("app/data_files_ui.rs", "the_quit_questions_pick_iterm2s_text", 2),
    ("app/dynamic_profiles_app.rs", "the_error_alert_follows_iterm2", 2),
    ("app/emu_ui.rs", "dropped_files_are_read_only_when_plain_and_local", 1),
    ("app/files_ui.rs", "a_refused_download_is_not_asked_about", 1),
    ("app/files_ui.rs", "download_confirmation_follows_iterm2", 1),
    ("app/files_ui.rs", "the_downloads_folder_is_probed_once_per_setting", 3),
    ("app/inline_chat_ui.rs", "each_chat_keeps_its_own_draft_in_the_panel", 1),
    ("app/log_ui.rs", "a_closed_logging_question_starts_nothing", 1),
    ("app/menu.rs", "the_pwsh_install_command_allows_scripts_and_quotes_the_path", 1),
    ("app/mod.rs", "terminfo_is_for_wsl_only", 2),
    ("app/open_file_ui.rs", "color_files_import_through_13t", 1),
    ("app/page_saver_app.rs", "the_alert_names_the_right_cause", 1),
    ("app/page_saver_app.rs", "the_alert_shows_sanitized_text_and_the_door_refuses_types", 1),
    ("app/page_saver_app.rs", "unfinished_saves_send_the_abandon", 1),
    ("app/prefs_ui.rs", "a_folder_linked_to_a_network_path_is_never_read_or_written", 4),
    ("app/prefs_ui.rs", "a_loaded_snapshot_loses_network_folders", 1),
    ("app/prefs_ui.rs", "a_silenced_quit_question_saved_as_lose_changes_is_shown", 1),
    ("app/prefs_ui.rs", "load_at_start_follows_iterm2", 1),
    ("app/prefs_ui.rs", "quit_skips_an_edited_location", 1),
    ("app/prefs_ui.rs", "save_now_follows_iterm2", 1),
    ("app/prefs_ui.rs", "written_snapshots_read_back", 1),
    ("app/pwm_app.rs", "a_changed_source_is_rebuilt", 1),
    ("app/script_runtime_ui.rs", "busy_banner_follows_iterm2", 3),
    ("app/script_runtime_ui.rs", "one_build_per_environment", 3),
    ("app/scripts_alerts.rs", "a_capped_open_question_is_counted_not_dropped_silently", 1),
    ("app/scripts_alerts.rs", "asks_follow_iterm2", 1),
    ("app/scripts_alerts.rs", "close_result_follows_iterm2", 1),
    ("app/scripts_alerts.rs", "closing_a_consent_question_refuses_it", 1),
    ("app/scripts_alerts.rs", "ssh_upload_close_is_cancel", 1),
    ("app/scripts_alerts.rs", "the_persons_questions_are_never_dropped", 1),
    ("app/scripts_app.rs", "autolaunch_skips_network_links", 1),
    ("app/scripts_app.rs", "menu_identifiers_reach_scripts", 3),
    ("app/session_params_app.rs", "answers_stay_with_the_session", 1),
    ("app/settings_export_ui.rs", "finish_import_applies_once", 1),
    ("app/settings_export_ui.rs", "import_never_reaches_a_protected_entry_through_an_alias", 1),
    ("app/ssh_panel_app.rs", "items_of_one_name_land_one_at_a_time", 1),
    ("app/statusbar_content.rs", "a_remote_folder_never_starts_or_reveals_here", 1),
    ("app/statusbar_content.rs", "job_chain_follows_iterm2", 1),
    ("app/tab_groups_ui.rs", "tab_icon_files_follow_iterm2", 2),
    ("app/toolbelt_more_ui.rs", "note_file_round_trips", 1),
    ("app/undo_ui.rs", "an_undo_entry_alive_at_quit_is_restorable_after_relaunch", 1),
    ("app/undo_ui.rs", "archived_float_preserves_real_geometry_without_shrinking", 1),
    ("app/url_handler_ui.rs", "handler_variables_cannot_split_the_line", 2),
    ("app/url_handler_ui.rs", "the_working_folder_is_a_local_drive_folder", 3),
    ("app/warnings_app.rs", "rebuild_spec", 1),
    ("app/warnings_app.rs", "sites_use_their_identifiers", 2),
    ("aps.rs", "scores_follow_iterm2", 1),
    ("archive.rs", "an_automatic_archive_name_keeps_itermarchive_and_a_log_keeps_log", 5),
    ("archive.rs", "archive_folders_follow_the_log_network_rule", 3),
    ("arrangement.rs", "an_ssh_sessions_home_is_remote", 2),
    ("arrangement.rs", "embedded_profiles_lose_network_folders", 2),
    ("arrangement.rs", "folders_follow_the_profile_rule", 2),
    ("arrangement.rs", "one_window", 1),
    ("arrangement.rs", "repairs_follow_iterm2", 3),
    ("arrangement.rs", "sessions_carry_profile_and_folder", 1),
    ("arrangement.rs", "start_folder_is_saved_and_restored_locally", 5),
    ("arrangement.rs", "trust_text_names_a_network_folder", 1),
    ("arrangement.rs", "trust_text_names_log_and_archive_targets", 2),
    ("arrangement.rs", "two_windows", 1),
    ("bell_badge.rs", "accept_file_wants_a_local_small_wav", 1),
    ("browser.rs", "a_browser_profile_starts_a_browser_only_with_the_setting", 1),
    ("browser.rs", "typed_urls_route_by_scheme", 1),
    ("browser_autofill.rs", "card_file_is_in_no_export_list", 1),
    ("browser_autofill.rs", "card_labels_follow_field_types", 1),
    ("browser_ctx.rs", "smart_actions_follow_iterm2", 1),
    ("browser_db.rs", "erase_removes_the_database_files", 1),
    ("browser_db.rs", "schema_follows_iterm2", 1),
    ("browser_db.rs", "the_file_is_judged_owner_only_and_replaced_when_corrupt", 1),
    ("browser_download.rs", "a_page_cannot_start_a_flood", 1),
    ("browser_extensions.rs", "a_folder_manifest_is_read_with_a_limit", 1),
    ("browser_extensions.rs", "an_approval_is_for_the_shared_browser_data", 1),
    ("browser_extensions.rs", "approvals_bind_profile_folder_and_manifest", 3),
    ("browser_extensions.rs", "debugger_and_native_messaging_are_warned_about", 2),
    ("browser_extensions.rs", "extension_folders_follow_iterm2", 3),
    ("browser_extensions.rs", "the_approval_lists_everything_the_manifest_asks_for", 2),
    ("browser_extensions.rs", "the_approval_lists_what_it_may_ask_for_later", 2),
    ("browser_pages.rs", "error_pages_follow_iterm2", 1),
    ("browser_pages.rs", "file_urls_follow_windows", 5),
    ("browser_pages.rs", "file_view_follows_iterm2", 5),
    ("browser_pages.rs", "page_requests_follow_the_main_frame_navigation", 1),
    ("browser_pages.rs", "pages_are_sandboxed", 1),
    ("browser_restore.rs", "a_deferred_profile_url_loads_as_outside_a_relaunch", 1),
    ("browser_settings_page.rs", "settings_privacy_follows_iterm2", 1),
    ("cc_status.rs", "summaries_follow_iterm2", 2),
    ("chat_input.rs", "a_dropped_item_that_links_to_a_network_path_is_never_touched", 5),
    ("chat_input.rs", "a_folder_names_everything_it_leaves_out", 2),
    ("chat_input.rs", "closing_the_drop_question_never_attaches", 2),
    ("chat_input.rs", "drafts_follow_iterm2", 1),
    ("chat_input.rs", "drops_sort_by_the_model_and_never_probe_network_paths", 3),
    ("chat_input.rs", "folders_list_sorted_capped_and_filtered", 2),
    ("chat_input.rs", "links_are_followed_only_inside_the_folder", 8),
    ("chat_input.rs", "message_building_follows_iterm2", 3),
    ("chat_input.rs", "the_limits_are_told_in_their_own_words_and_counted", 4),
    ("chat_view.rs", "attachment_paths_stay_under_the_chat", 3),
    ("chat_window_ui.rs", "only_web_and_mail_links_are_clickable", 1),
    ("claude_code.rs", "config_dir_follows_windows", 9),
    ("claude_code.rs", "health_follows_iterm2", 1),
    ("claude_code.rs", "menu_rule_follows_iterm2", 1),
    ("claude_code.rs", "merge_follows_iterm2", 1),
    ("claude_code.rs", "settings_read_follows_windows", 1),
    ("claude_code.rs", "strip_follows_iterm2", 1),
    ("claude_code.rs", "texts_follow_iterm2", 2),
    ("code_review.rs", "a_typed_model_is_used_next_review", 4),
    ("code_review.rs", "argv", 1),
    ("code_review.rs", "review_prompt_is_one_argument", 4),
    ("codecierge.rs", "feed_follows_iterm2", 2),
    ("color_presets.rs", "itermcolors_round_trip", 1),
    ("command_syntax.rs", "checker_follows_iterm2", 3),
    ("completion.rs", "completion_keys_follow_iterm2", 3),
    ("composer.rs", "replace_selection_or_all_follows_iterm2", 1),
    ("composer_worker.rs", "fake", 6),
    ("composer_worker.rs", "listings_are_capped", 2),
    ("composer_worker.rs", "listings_follow_the_rules", 2),
    ("composer_worker.rs", "the_worker_answers_every_job_once", 1),
    ("conductor.rs", "skipped_files_reach_the_pane", 1),
    ("conductor_framer.rs", "decode_wire_cmd", 1),
    ("coprocess.rs", "coprocess_drops_pass_the_union_rule", 4),
    ("coprocess.rs", "dropped_names_cannot_run_commands", 3),
    ("coprocess.rs", "dropped_names_follow_the_key", 2),
    ("coprocess.rs", "dropped_names_refuse_the_reviewed_attacks", 3),
    ("coprocess.rs", "file_drop_command", 2),
    ("crash_report.rs", "private_paths_are_removed", 3),
    ("default_term.rs", "delegation_follows_windows", 1),
    ("default_term.rs", "embedding_is_only_the_sole_argument", 1),
    ("default_term.rs", "registration_follows_com", 1),
    ("default_term.rs", "the_command_line_com_makes_is_an_embedding_start", 2),
    ("default_term.rs", "the_previous_pair_is_saved_once_and_restored", 1),
    ("dlog.rs", "flush_follows_iterm2", 2),
    ("dlog.rs", "temp_on_a_share_falls_back", 1),
    ("dynamic_profiles.rs", "dynamic_errors_follow_iterm2", 2),
    ("dynamic_profiles.rs", "dynamic_files_follow_iterm2", 4),
    ("dynamic_profiles.rs", "dynamic_folder_uses_the_one_network_judge", 3),
    ("dynamic_profiles.rs", "dynamic_limits_hold", 1),
    ("dynamic_profiles.rs", "dynamic_loader_follows_what_the_handle_says", 1),
    ("dynamic_profiles.rs", "dynamic_profile_goes_through_the_one_write_point", 1),
    ("dynamic_profiles.rs", "dynamic_profiles_go_through_the_one_path_judge", 1),
    ("dynamic_profiles.rs", "dynamic_trust_is_a_gate_on_the_folder_and_each_file", 1),
    ("dynamic_profiles.rs", "rewrite_follows_iterm2", 1),
    ("dynamic_profiles.rs", "the_error_alert_counts_each_bad_file_once", 1),
    ("dynamic_profiles_trust.rs", "a_folder_the_person_just_made_is_trusted", 1),
    ("file_serve.rs", "a_folder_lists_and_a_file_is_a_page", 1),
    ("file_serve.rs", "confinement_is_judged_on_the_final_path", 6),
    ("file_serve.rs", "every_file_answer_runs_no_script", 1),
    ("file_serve.rs", "inside_compares_whole_components", 8),
    ("git_state.rs", "bare_repo_names_linked_to_a_share_are_refused", 1),
    ("git_state.rs", "find_git_and_git_program_follow_os_paths", 1),
    ("git_state.rs", "git_polling_follows_iterm2", 9),
    ("git_state.rs", "hostile_repos_are_not_polled", 4),
    ("git_state.rs", "invalidating_a_path_forgets_its_keys", 1),
    ("git_state.rs", "links_inside_git_dir_stay_local", 2),
    ("git_state.rs", "log_is_hardened_and_truncated_like_iterm2", 1),
    ("git_state.rs", "run_anyway_needs_a_vetted_repository", 2),
    ("git_state.rs", "stale_poll_results_are_dropped", 2),
    ("git_state.rs", "timeouts_are_remembered_per_directory", 2),
    ("git_state.rs", "worker_cache_follows_iterm2", 1),
    ("git_wrapper.rs", "wrapper_prints_like_iterm2", 4),
    ("host.rs", "signal_child", 1),
    ("host_identity.rs", "powershell_and_rust_agree", 2),
    ("host_proto.rs", "all", 2),
    ("host_proto.rs", "launch_with_round_trips", 1),
    ("import.rs", "imported_profiles_lose_every_network_path", 3),
    ("import.rs", "imported_profiles_lose_network_folders", 2),
    ("inline_file.rs", "the_save_dialog_is_offered_the_neutral_name", 1),
    ("interp.rs", "cmd_templates_use_the_one_builder", 1),
    ("jobtitle.rs", "parts", 2),
    ("jumplist.rs", "jump_list_follows_the_dock_menu", 1),
    ("jumplist.rs", "link_arguments_round_trip", 1),
    ("jumplist.rs", "recents_are_bounded_and_load_defensively", 1),
    ("kitty.rs", "file_media_refuse_what_they_should", 1),
    ("kitty.rs", "windows_config_folder_is_refused", 1),
    ("kitty_dnd.rs", "a_big_drop_is_not_read_up_front", 1),
    ("kitty_dnd.rs", "drops_follow_registration", 1),
    ("kitty_dnd.rs", "kitty_dnd_is_bounded", 1),
    ("launch.rs", "decode_refuses_hostile_messages", 1),
    ("launch.rs", "forwarding_round_trips", 1),
    ("launch.rs", "jump_list_args_round_trip_through_the_parser", 1),
    ("link_scheme.rs", "a_renamed_interpreter_is_caught_by_its_version_info", 1),
    ("link_scheme.rs", "a_renamed_rundll32_is_caught_by_every_spelling_of_its_names", 1),
    ("link_scheme.rs", "ask_once_per_scheme_and_remember", 2),
    ("link_scheme.rs", "no_file_is_touched_before_the_scheme_and_the_path_pass", 4),
    ("link_scheme.rs", "no_handler_and_interpreters_are_refused", 1),
    ("link_scheme.rs", "runtimes_and_lolbins_are_refused", 1),
    ("link_scheme.rs", "system32_row_is_refused", 1),
    ("link_scheme.rs", "the_real_machine_names_its_trusted_folders_and_drives", 1),
    ("link_scheme.rs", "the_system_folder_exception_is_exact", 2),
    ("link_scheme.rs", "trailing_dots_spaces_and_streams_cannot_dodge_the_excluded_folders", 1),
    ("localfs.rs", "a_person_picked_path_may_be_on_a_share", 2),
    ("localfs.rs", "a_refused_path_is_never_judged", 1),
    ("marks.rs", "location_keeps_the_machine_token", 2),
    ("marks.rs", "path_marks_move_with_rows_and_end_with_the_program", 1),
    ("netpath.rs", "device_map_targets_are_classified", 1),
    ("netpath.rs", "drive_kinds_follow_the_ruling", 2),
    ("netpath.rs", "long_path_spellings_get_the_same_checks", 1),
    ("netpath.rs", "netpath_follows_iterm2", 3),
    ("netpath.rs", "the_cheap_checks_run_before_any_link_read", 1),
    ("netpath.rs", "the_drive_type_is_asked_only_for_a_local_volume", 2),
    ("netpath.rs", "unc_is_never_probed_even_when_allowed", 1),
    ("open_file.rs", "a_flood_of_open_requests_is_capped", 2),
    ("open_file.rs", "confirm_title_is_safe_text", 2),
    ("open_file.rs", "explorer_opens_are_batched_not_dropped", 6),
    ("open_file.rs", "initial_text_follows_iterm2", 7),
    ("open_file.rs", "open_kinds_follow_iterm2", 1),
    ("open_file.rs", "open_refuses_a_network_path_before_any_probe", 2),
    ("open_file.rs", "open_with_entries_name_only_termurion", 1),
    ("open_file.rs", "run_text_follows_the_shell", 2),
    ("open_file.rs", "silenced_ok_does_not_cover_a_marked_file", 1),
    ("open_quickly.rs", "items_follow_iterm2", 1),
    ("osc.rs", "bare_progress_stops", 1),
    ("page_saver.rs", "d", 1),
    ("page_saver.rs", "save_destination_follows_windows", 1),
    ("pane.rs", "injected_powershell_emits_marks", 1),
    ("pane.rs", "relaunch_takes_every_shell_field_from_the_fresh_pane", 3),
    ("pathnav.rs", "navigator_choice_follows_iterm2", 4),
    ("pathnav.rs", "navigator_list_follows_iterm2", 5),
    ("pathnav.rs", "path_candidates_follow_iterm2", 1),
    ("pathnav.rs", "the_union_refusal_applies_to_every_shell", 1),
    ("platform/paths.rs", "local_path_follows_the_os", 3),
    ("platform/proc_table.rs", "a_childs_folder_length_is_bounded_and_even", 3),
    ("platform/unix/pty.rs", "a_missing_program_reports_the_command", 1),
    ("porthole/mod.rs", "links_resolve_and_ask", 1),
    ("porthole/mod.rs", "relative_images_resolve_against_the_file", 1),
    ("porthole/mod.rs", "runnable_files_are_revealed", 5),
    ("porthole/render.rs", "bad_css_falls_to_template", 1),
    ("probe.rs", "wsl_path_maps_drive_letters", 1),
    ("proctree.rs", "ancestors_exclude_the_root", 1),
    ("proctree.rs", "deepest_console_descendant_wins", 3),
    ("proctree.rs", "end_connection_targets_it2ssh_and_its_ssh_deepest_first", 1),
    ("proctree.rs", "programs_under_a_gui_program_are_not_the_job", 1),
    ("profile.rs", "recycle_falls_back_home", 1),
    ("profile.rs", "ssh_command_line_follows_iterm2", 1),
    ("prompted.rs", "a_program_cannot_set_a_network_start_folder", 1),
    ("prompted.rs", "background_image_file_lists", 2),
    ("prompted.rs", "network_path_is_the_one_rule", 2),
    ("prompted.rs", "network_paths_are_refused", 2),
    ("pwm_cli.rs", "op_paths_edge_cases", 5),
    ("pwm_cli.rs", "resolve_op_follows_iterm2", 5),
    ("pwm_keepassxc.rs", "a_slow_listing_keeps_every_name_and_warns", 1),
    ("pwm_keepassxc.rs", "keepassxc_adapter_follows_iterm2", 1),
    ("pwm_shell_env.rs", "adapters_find_tools_on_the_shell_path", 1),
    ("reg.rs", "registry_apply_writes_only_changes", 1),
    ("remote_prefs.rs", "a_folder_with_only_the_iterm2_plist_uses_it", 1),
    ("remote_prefs.rs", "writable_probes_and_cleans_up", 1),
    ("resident.rs", "downloads_follow_iterm2", 3),
    ("resize_live.rs", "alt_child_cmd", 1),
    ("restore_state.rs", "undo_archives_are_saved_with_the_windows", 1),
    ("save_panel.rs", "save_panel_remembers_local_folders_only", 1),
    ("screenshot.rs", "save_paths_keep_the_chosen_name", 3),
    ("script_console_ui.rs", "console_buttons_follow_iterm2", 1),
    ("script_deps.rs", "confirmation_names_the_configured_index", 2),
    ("script_deps.rs", "editor_state_follows_iterm2", 1),
    ("script_deps.rs", "pip_commands_follow_iterm2", 2),
    ("script_history.rs", "calls_follow_iterm2", 1),
    ("script_history.rs", "entries_follow_iterm2", 1),
    ("script_history.rs", "launched", 2),
    ("script_launch.rs", "launch_env_follows_iterm2", 1),
    ("script_launch.rs", "suite_launch_env_and_py_shim_follow_os", 1),
    ("script_new.rs", "new_script_names_follow_iterm2", 1),
    ("script_runtime.rs", "commands_follow_iterm2", 9),
    ("script_runtime.rs", "setup_cfg_follows_iterm2", 2),
    ("script_runtime.rs", "versions_follow_iterm2", 2),
    ("script_statusbar.rs", "status_bar_recovery_follows_iterm2", 3),
    ("scripts.rs", "custom_folder_through_a_network_link_is_never_probed", 9),
    ("scripts.rs", "roots_never_follow_network_links", 1),
    ("scripts.rs", "scripts_folder_follows_iterm2", 1),
    ("scripts_scan.rs", "scanner_refuses_a_folder_through_a_network_link", 1),
    ("semantic.rs", "a_pre_quoted_placeholder_stays_one_argument", 1),
    ("semantic.rs", "drive_paths_never_open_as_urls", 1),
    ("semantic.rs", "editor_spawns_without_a_shell", 5),
    ("semantic.rs", "executables_are_shown_not_run", 5),
    ("semantic.rs", "links_open_only_safe_schemes", 2),
    ("semantic.rs", "only_send_and_coprocess_need_a_live_session", 1),
    ("semantic.rs", "open_file_is_never_a_protocol_open", 1),
    ("semantic.rs", "other_schemes_become_open_scheme_unless_blocked", 1),
    ("semantic.rs", "percent_never_reaches_cmd", 2),
    ("semantic.rs", "semantic_history_command_quotes_for_cmd", 10),
    ("semantic.rs", "send_text_refuses_control_characters_in_values_only", 3),
    ("semantic.rs", "shell_open_encodes_every_web_target", 1),
    ("semantic.rs", "split_matches_the_system", 1),
    ("semantic.rs", "the_handler_is_asked_only_for_web_urls", 3),
    ("semantic.rs", "url_action_percent_encodes", 1),
    ("semantic.rs", "web_links_reach_shellexecute_encoded", 1),
    ("session_end.rs", "restart_reuses_the_start_folder", 5),
    ("session_env.rs", "a_dash_entry_removes_a_variable", 2),
    ("session_env.rs", "appdata_refuses_network_paths", 1),
    ("session_env.rs", "env_block_follows_windows", 2),
    ("session_env.rs", "merge_drops_entries_with_a_nul", 1),
    ("session_env.rs", "posix_vars_follow_iterm2", 1),
    ("session_env.rs", "session_env_follows_iterm2", 4),
    ("session_env.rs", "ssh_vars_reach_the_environment", 1),
    ("session_env.rs", "wslenv_lists_term_for_wsl", 1),
    ("session_log.rs", "an_automatic_log_name_always_ends_in_dot_log", 4),
    ("session_log.rs", "asciicast_follows_iterm2", 2),
    ("session_log.rs", "auto_log_path_follows_iterm2", 11),
    ("session_log.rs", "auto_log_path_never_follows_a_network_folder_a_program_could_name", 3),
    ("session_log.rs", "file_names_cannot_escape_or_hit_devices", 3),
    ("session_log.rs", "file_names_follow_iterm2", 5),
    ("session_log.rs", "program_set_values_are_one_path_segment", 6),
    ("session_log.rs", "the_joined_path_goes_through_the_network_filter", 2),
    ("session_log.rs", "unc_log_folders_are_never_probed", 1),
    ("settings_export.rs", "archive_follows_the_rule", 1),
    ("settings_export.rs", "erase_plan_follows_iterm2", 1),
    ("settings_export.rs", "import_erase_texts_follow_iterm2", 1),
    ("settings_keys.rs", "prefs_row_enabling_follows_iterm2", 6),
    ("settings_profile_actions.rs", "json_errors_are_iterms", 1),
    ("settings_ssh.rs", "browse_never_probes_a_network_path", 1),
    ("settings_ssh.rs", "sheet_ok_reads_the_fields", 1),
    ("settings_ui.rs", "background_checkbox_follows_iterm2", 4),
    ("settings_ui.rs", "copy_to_profile_follows_iterm2", 1),
    ("settings_ui.rs", "profile_custom_indicators_follow_iterm2", 2),
    ("settings_ui.rs", "url_schemes_control_stores_nothing_in_the_profile", 1),
    ("sh_context.rs", "filename_parts_follow_iterm2", 2),
    ("shell_inject.rs", "inject_refuses_odd_quotes", 1),
    ("shell_inject.rs", "injection_command_line_is_quoted", 3),
    ("shell_inject.rs", "injection_follows_iterm2", 1),
    ("smartsel.rs", "a_pre_quoted_capture_stays_one_argument", 1),
    ("smartsel.rs", "folder_host_and_user_are_quoted_for_cmd", 1),
    ("ssh_args.rs", "ssh_config_follows_ssh", 2),
    ("ssh_config.rs", "add_file_follows_iterm2", 1),
    ("ssh_config.rs", "sheet_rules_follow_iterm2", 1),
    ("ssh_config.rs", "ssh_config_follows_iterm2", 2),
    ("ssh_files.rs", "remote_document_links_never_open_here", 1),
    ("ssh_files.rs", "upload_confirmation_follows_iterm2", 2),
    ("ssh_inject.rs", "destinations_follow_iterm2", 4),
    ("ssh_inject.rs", "grouping_follows_iterm2", 4),
    ("ssh_inject.rs", "links_to_network_paths_are_refused", 4),
    ("ssh_inject.rs", "tarball_follows_iterm2", 1),
    ("ssh_local.rs", "free_space_is_read", 1),
    ("ssh_probe.rs", "cmdline_quotes_like_std", 1),
    ("ssh_probe.rs", "ssh_args_follow_the_probe", 2),
    ("ssh_session.rs", "profile_it2ssh_follows_ensure", 1),
    ("ssh_suggest.rs", "a_framed_pane_never_lists_this_pcs_folder", 1),
    ("ssh_url.rs", "ssh_commands_follow_iterm2", 2),
    ("start_dir.rs", "a_unc_path_is_never_probed", 2),
    ("start_dir.rs", "expanded_directory_from_a_remote_pane_is_not_expanded", 2),
    ("start_dir.rs", "initial_directory_follows_iterm2", 4),
    ("start_dir.rs", "scrub_value_cleans_the_ssh_dict", 2),
    ("start_dir.rs", "window_recycle_uses_the_previous_window", 2),
    ("statusbar_text.rs", "directory_variants_follow_iterm2", 6),
    ("svg_icon.rs", "hostile_svg_is_refused", 1),
    ("tab_icons.rs", "user_maps_follow_iterm2", 1),
    ("terminfo.rs", "ensure_writes_and_repairs", 1),
    ("tmux_launch.rs", "path_search_tries_the_endings", 3),
    ("toolbelt_tools.rs", "list_tools_follow_iterm2", 3),
    ("trigger_eval.rs", "capture_output_commands_pass_the_cmd_refusal", 1),
    ("trigger_eval.rs", "interpolated_values_in_the_templates_quotes_stay_one_argument", 2),
    ("trigger_file.rs", "malformed_trigger_files_follow_iterm2", 2),
    ("undo_close.rs", "path", 1),
    ("url_launch.rs", "a_server_that_is_not_termurion_gets_no_request", 1),
    ("url_launch.rs", "every_kind", 1),
    ("url_launch.rs", "forward_and_listen", 1),
    ("url_launch.rs", "the_server_must_be_termurion", 1),
    ("url_open.rs", "external_schemes_are_one_list", 1),
    ("url_open.rs", "ftp_commands_follow_iterm2", 1),
    ("url_open.rs", "telnet_commands_follow_iterm2", 1),
    ("url_schemes.rs", "a_system_scheme_is_never_registered", 1),
    ("url_schemes.rs", "exe", 1),
    ("url_schemes.rs", "scheme_binding_follows_iterm2", 4),
    ("url_schemes.rs", "the_question_names_every_handler_it_replaces", 2),
    ("util_git.rs", "it2git_follows_the_script", 1),
    ("util_imgls.rs", "imgls_follows_the_script", 1),
    ("util_it2ssh.rs", "it2ssh_errors_follow_iterm2", 1),
    ("util_it2ssh.rs", "it2ssh_exits_with_ssh_status", 1),
    ("util_it2ssh.rs", "it2ssh_runs_ssh_like_iterm2", 1),
    ("util_query.rs", "it2ul_follows_the_script", 2),
    ("util_tip.rs", "it2tip_follows_the_script", 6),
    ("webhost.rs", "a_local_page_sends_no_document_request_the_verdict_did_not_allow", 1),
    ("webhost.rs", "extension_events_are_classed", 1),
    ("webhost.rs", "fixed_runtime_hint_is_judged", 3),
    ("webhost.rs", "local_pages_link_only_inside_the_listing_root", 1),
    ("webhost.rs", "nav_verdict_guard_cancels_local_navigations_from_a_page", 1),
    ("webhost.rs", "runtime_outcome_follows_iterm2", 1),
    ("wintitle.rs", "title_interpolation_follows_iterm2", 2),
    ("workgroup_run.rs", "a_member_never_runs_git_unchecked", 1),
    ("workgroup_run.rs", "commands_are_argv_never_quoted_text", 3),
    ("zip_check.rs", "remote_zips_refuse_hostile_entries", 1),
];

/// A string literal in source: its byte span and its content as written (escapes of `\\` undone).
struct Lit {
    start: usize,
    end: usize,
    text: String,
}

/// The string literals of `s` (plain, byte and raw), skipping char literals and comments.
fn literals(s: &str) -> Vec<Lit> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            break;
        }
        if c == b'\'' {
            // A char literal ('"', '\'', 'x'); a lifetime has no closing quote right after.
            if b.get(i + 1) == Some(&b'\\') && b.get(i + 3) == Some(&b'\'') {
                i += 4;
                continue;
            }
            if b.get(i + 2) == Some(&b'\'') {
                i += 3;
                continue;
            }
            i += 1;
            continue;
        }
        let prev_word = i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
        if c == b'r' && !prev_word {
            let mut j = i + 1;
            while b.get(j) == Some(&b'#') {
                j += 1;
            }
            if b.get(j) == Some(&b'"') {
                let hashes = j - i - 1;
                let close: Vec<u8> = std::iter::once(b'"').chain(std::iter::repeat_n(b'#', hashes)).collect();
                let from = j + 1;
                if let Some(at) = s[from..].find(std::str::from_utf8(&close).unwrap()) {
                    out.push(Lit { start: i, end: from + at + close.len(), text: s[from..from + at].to_string() });
                    i = from + at + close.len();
                    continue;
                }
            }
        }
        if c == b'"' {
            let mut j = i + 1;
            while j < b.len() && b[j] != b'"' {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            let end = (j + 1).min(b.len());
            out.push(Lit { start: i, end, text: s[i + 1..j.min(b.len())].replace("\\\\", "\\") });
            i = end;
            continue;
        }
        i += 1;
    }
    out
}

/// Whether text holds a Windows path: a drive path (`C:\` or `C:/`, the letter not part of a word), a
/// backslash UNC start, or a Windows shell name.
fn windows_text(t: &str) -> bool {
    let b = t.as_bytes();
    if t.starts_with("\\\\") || t.contains("pwsh.exe") || t.contains("powershell.exe") {
        return true;
    }
    (0..b.len().saturating_sub(2)).any(|i| b[i].is_ascii_alphabetic() && b[i + 1] == b':' && (b[i + 2] == b'\\' || b[i + 2] == b'/') && (i == 0 || !b[i - 1].is_ascii_alphanumeric()))
}

/// `s` without the `w(..)`, `by(..)` and `by_os(..)` calls: what is written inside them names both OSes.
fn strip_spelled(s: &str) -> String {
    let lits = literals(s);
    let in_lit = |i: usize| lits.iter().any(|l| i >= l.start && i < l.end);
    let b = s.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    'outer: while i < b.len() {
        for name in ["by_os(", "by(", "w("] {
            if s[i..].starts_with(name) && !in_lit(i) && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')) {
                let mut depth = 0i32;
                let mut j = i + name.len() - 1;
                while j < b.len() {
                    if !in_lit(j) {
                        match b[j] {
                            b'(' => depth += 1,
                            b')' => {
                                depth -= 1;
                                if depth == 0 {
                                    i = j + 1;
                                    continue 'outer;
                                }
                            }
                            _ => {}
                        }
                    }
                    j += 1;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// The (open, close) counts of `open_ch`/`close_ch` in `s`, outside string literals.
fn depth_change(s: &str, open_ch: u8, close_ch: u8) -> i32 {
    let lits = literals(s);
    let mut d = 0;
    for (i, &c) in s.as_bytes().iter().enumerate() {
        if lits.iter().any(|l| i >= l.start && i < l.end) {
            continue;
        }
        if c == b'/' && s.as_bytes().get(i + 1) == Some(&b'/') {
            break;
        }
        if c == open_ch {
            d += 1;
        } else if c == close_ch {
            d -= 1;
        }
    }
    d
}

const SINKS: [&str; 10] = ["Path::new(", "PathBuf::from(", ".join(", "std::fs::", "localfs::", "Command::new", "create_dir", ".exists()", ".is_dir()", ".is_file()"];

/// Whether the (already stripped) statement gives a Windows path literal to a sink.
fn flagged(stmt: &str) -> bool {
    let stripped = strip_spelled(stmt);
    let lits: Vec<Lit> = literals(&stripped).into_iter().filter(|l| windows_text(&l.text)).collect();
    if lits.is_empty() {
        return false;
    }
    if SINKS.iter().any(|s| stripped.contains(s)) {
        return true;
    }
    let t = stripped.trim_start();
    if t.starts_with("let ") {
        return true;
    }
    lits.iter().any(|l| {
        let before = stripped[..l.start].trim_end();
        let after = &stripped[l.end..];
        before.ends_with(':') && !before.ends_with("::") || after.starts_with(".into()") || after.starts_with(".to_string()") || after.starts_with(".to_owned()") || before.ends_with("String::from(")
    })
}

/// Where a function's body starts, and whether it opens with a whole-test gate.
fn gated_whole(body: &[&str]) -> bool {
    body.iter().map(|l| l.trim()).find(|l| !l.is_empty() && !l.starts_with("//") && !l.ends_with('{') || l.starts_with("if ")).is_some_and(|first| {
        ["if !crate::platform::windows_only(", "if !windows_only(", "if !crate::platform::program_available(", "if !program_available("].iter().any(|g| first.starts_with(g))
    })
}

/// The functions of `text`'s test code that hold a flagged statement, as (name, flagged statements).
/// `use_lists` false ignores `NEUTRAL` and `TEXT_ONLY` (to see what they must cover).
pub fn scan(rel: &str, text: &str, use_lists: bool) -> Vec<(String, usize)> {
    if use_lists { scan_with(rel, text, NEUTRAL, TEXT_ONLY) } else { scan_with(rel, text, &[], &[]) }
}

/// `scan` against the given lists.
pub fn scan_with(rel: &str, text: &str, neutral: &[&str], text_only: &[(&str, &str, usize)]) -> Vec<(String, usize)> {
    scan_in(rel, text, false, neutral, text_only)
}

/// `scan_with`, where `whole` says the file is test code from its first line (a `#[cfg(test)] mod x;`
/// declares it; see `test_mod_files`).
pub fn scan_in(rel: &str, text: &str, whole: bool, neutral: &[&str], text_only: &[(&str, &str, usize)]) -> Vec<(String, usize)> {
    let lines: Vec<&str> = text.lines().collect();
    let whole_file = whole || rel.ends_with("/tests.rs") || rel == "tests.rs" || rel.contains("/tests/");
    let start = if whole_file { Some(0) } else { (0..lines.len()).find(|&i| test_mod_at(&lines, i).is_some_and(|(m, _)| lines[m].trim_end().ends_with('{'))) };
    let Some(start) = start else { return Vec::new() };
    let mut out = Vec::new();
    let mut i = start;
    while i < lines.len() {
        let t = lines[i].trim_start();
        let is_fn = t.starts_with("fn ") || t.starts_with("pub fn ") || t.starts_with("pub(crate) fn ") || t.starts_with("pub(super) fn ") || t.starts_with("async fn ");
        if !is_fn {
            i += 1;
            continue;
        }
        let indent = &lines[i][..lines[i].len() - t.len()];
        let name = t.split("fn ").nth(1).unwrap_or("").split(['(', '<']).next().unwrap_or("").to_string();
        let (body, next): (Vec<String>, usize) = if let Some(parts) = one_line_body(t) {
            (parts, i + 1)
        } else {
            // The signature may span lines; the body opens at the first line ending in `{`.
            let Some(open) = (i..lines.len().min(i + 12)).find(|&j| lines[j].trim_end().ends_with('{')) else {
                i += 1;
                continue;
            };
            let Some(end) = (open..lines.len()).find(|&j| lines[j] == format!("{indent}}}")) else {
                i += 1;
                continue;
            };
            (lines[open + 1..end].iter().map(|l| l.to_string()).collect(), end + 1)
        };
        let body: Vec<&str> = body.iter().map(String::as_str).collect();
        let (whole, count) = count_flagged(&body);
        if count > 0 && !whole {
            let allowed = if neutral.iter().any(|n| n.starts_with(&format!("{rel}:{name}:"))) {
                usize::MAX
            } else {
                text_only.iter().find(|(f, n, _)| *f == rel && *n == name).map_or(0, |(_, _, c)| *c)
            };
            if count > allowed {
                out.push((name, count));
            }
        }
        i = next;
    }
    out
}

/// Whether a function body opens with a whole-test gate, and how many of its statements are flagged.
fn count_flagged(body: &[&str]) -> (bool, usize) {
    let whole = gated_whole(body);
    let mut count = 0;
    let mut k = 0;
    while k < body.len() {
        let l = body[k];
        let tl = l.trim();
        if tl.is_empty() || tl.starts_with("//") {
            k += 1;
            continue;
        }
        // A windows-only block is skipped. Its `else` arm is the other OS: the skip ends at `} else`,
        // so that arm is scanned.
        if (tl.starts_with("if crate::platform::IS_WINDOWS {") || tl.starts_with("if IS_WINDOWS {")) && !tl.contains("else") {
            let mut depth = depth_change(l, b'{', b'}');
            k += 1;
            while depth > 0 && k < body.len() {
                if depth == 1 && body[k].trim_start().starts_with("} else") {
                    k += 1;
                    break;
                }
                depth += depth_change(body[k], b'{', b'}');
                k += 1;
            }
            continue;
        }
        // Join the statement across lines while a ( or [ is open.
        let mut stmt = l.to_string();
        let mut paren = depth_change(l, b'(', b')') + depth_change(l, b'[', b']');
        k += 1;
        while paren > 0 && k < body.len() {
            stmt.push(' ');
            stmt.push_str(body[k].trim());
            paren += depth_change(body[k], b'(', b')') + depth_change(body[k], b'[', b']');
            k += 1;
        }
        if flagged(&stmt) {
            count += 1;
        }
    }
    (whole, count)
}

/// The statements of a function written on one line (`fn t() { a; b }`), or None when its body spans lines.
fn one_line_body(line: &str) -> Option<Vec<String>> {
    let lits = literals(line);
    let in_lit = |i: usize| lits.iter().any(|l| i >= l.start && i < l.end);
    let b = line.as_bytes();
    let open = (0..b.len()).find(|&i| b[i] == b'{' && !in_lit(i))?;
    let close = (0..b.len()).rev().find(|&i| b[i] == b'}' && !in_lit(i))?;
    if close <= open || depth_change(line, b'{', b'}') != 0 || !line[close + 1..].trim().is_empty() {
        return None;
    }
    let inner = &line[open + 1..close];
    let mut parts = Vec::new();
    let mut from = 0;
    for (i, c) in inner.bytes().enumerate() {
        if c == b';' && !in_lit(open + 1 + i) {
            parts.push(inner[from..=i].trim().to_string());
            from = i + 1;
        }
    }
    parts.push(inner[from..].trim().to_string());
    Some(parts.into_iter().filter(|p| !p.is_empty()).collect())
}

/// Whether a `cfg` attribute line can hold on Unix (a `windows`-only one cannot).
fn unix_too(attr: &str) -> bool {
    !attr.contains("windows") || attr.contains("not(")
}

/// The `#[cfg(test)]` (or `#[cfg(all(test, ..))]`) at line `i` that a `mod` follows after any more
/// attributes and comments: (the mod's line, its `#[path = ".."]` if given). A Windows-only test module
/// is not the scan's business.
fn test_mod_at(lines: &[&str], i: usize) -> Option<(usize, Option<String>)> {
    let t = lines[i].trim();
    if !(t == "#[cfg(test)]" || t.starts_with("#[cfg(all(test,") && unix_too(t)) {
        return None;
    }
    let mut path = None;
    let mut j = i + 1;
    while j < lines.len() {
        let l = lines[j].trim();
        if let Some(p) = l.strip_prefix("#[path = \"").and_then(|r| r.strip_suffix("\"]")) {
            path = Some(p.to_string());
        } else if l.starts_with("#[cfg(") && !unix_too(l) {
            return None;
        } else if !(l.starts_with("#[") || l.starts_with("//")) {
            break;
        }
        j += 1;
    }
    let l = lines.get(j)?.trim_start();
    let l = l.strip_prefix("pub").map_or(l, |r| r.trim_start_matches(|c: char| c != ' ').trim_start());
    l.starts_with("mod ").then_some((j, path))
}

/// The files (relative to `src`, `/` separated) that `#[cfg(test)] mod x;` lines in `rel` declare: test
/// code from their first line. Both `x.rs` and `x/mod.rs` are named; the caller keeps what exists.
pub fn test_mod_files(rel: &str, text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let (here, file) = rel.rsplit_once('/').unwrap_or(("", rel));
    let join = |d: &str, f: &str| if d.is_empty() { f.to_string() } else { format!("{d}/{f}") };
    // `mod x;` looks beside lib.rs, main.rs and mod.rs, else in the folder named after the file.
    let mod_dir = if ["lib.rs", "main.rs", "mod.rs"].contains(&file) { here.to_string() } else { join(here, file.trim_end_matches(".rs")) };
    let mut out = Vec::new();
    for i in 0..lines.len() {
        let Some((m, path)) = test_mod_at(&lines, i) else { continue };
        let Some(decl) = lines[m].trim_end().strip_suffix(';') else { continue };
        let name = decl.rsplit(' ').next().unwrap_or("");
        match path {
            Some(p) => out.push(join(here, &p)),
            None => {
                out.push(join(&mod_dir, &format!("{name}.rs")));
                out.push(join(&mod_dir, &format!("{name}/mod.rs")));
            }
        }
    }
    out
}
