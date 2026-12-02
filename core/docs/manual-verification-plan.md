# launcher/core — Manual and Native Verification Plan

## Current acceptance run — 28 November 2026

Use the integrated core revision containing `571be0c` and GUI `a7ad775` or later.
Run from the core repository on each real OS:

```powershell
# Native Windows (PowerShell)
$evidence = Join-Path $env:TEMP ("sonata-native-" + [guid]::NewGuid())
python docs/verify-platform.py --output $evidence
```

```bash
# Native macOS
run=$(mktemp -d)
python3 docs/verify-platform.py --output "$run/core"
```

The runner now includes Clippy. Preserve report.json and logs. A native-core PASS covers executed Rust tests, not live installer/JVM/UI acceptance. Cross-compile-only and Wine are separate scopes.

Additionally confirm execution of: `prism_26_3_selects_platform_libraries_before_and_after_profile_serialization`, `verified_index_publication_and_reinstall_use_the_same_bytes`, `completed_profiles_reach_launch_without_legacy_links_for_every_loader`, `manual_policy_survives_restart_and_preserves_collectable_content_until_requested`. Windows also runs the five `utils::process_group::windows::tests` (including the fixture); Darwin runs the signed-device identity regressions. Zero selected tests is not PASS.

For the reported failure, use disposable launcher data: set `SONATA_MC_HOME` to a new empty directory before starting GUI; the launcher creates its `.sonata` subtree there. Unset DATABASE_URL and CURSEFORGE_API_KEY. Install Vanilla 26.3, then available Fabric and Forge releases for 26.3 separately. Record actual available loader versions; unavailable releases are not silently replaced with another Minecraft version. Also test one earlier supported version and NeoForge/Quilt/Cleanroom where supported (Cleanroom uses 1.12.2).

Expected: Verify Files completes, completed profile survives restart, and launch reaches the main menu. On any failure preserve the complete error/cause, file path, loader/version, Java, OS/architecture and logs. A missing completed profile after a failed install must refuse launch; its message alone does not diagnose the installation failure. Actual 26.3 installs/main-menu launch remain pending.

Settings acceptance: Manual survives restart; Clean up now reports each domain and keeps live/unknown-owned data; returning to Settings during work retains the pending state; a failed save retains the last confirmed mode. Windows Job Object acceptance also needs real JVM descendants and nested jobs on native Windows. The broad JVM read/network sandbox and macOS containment remain open; job lifetime checks alone do not close them.


## Platform installation follow-up (27 November 2026)

- On macOS, run `cargo test --locked --lib utils::files::identity::tests`.
  Both `stat_identity_agrees_with_metadata_for_the_same_open_file` and
  `stat_identity_preserves_native_device_number_encoding` must execute and pass.
  Keep the APFS volume information and test log. PLATFORM-01 remains native
  validation pending until this run is recorded.
- The reported Verify Files failure at `3c9cb27` with Minecraft 26.3 and
  Vanilla/Fabric/Forge remains a separate investigation. Preserve the full
  typed installation error and loader/version per case; the Darwin identity
  fix addresses a later regression and does not itself close that report.
- PLATFORM-02: run `cargo test --locked --lib instance::download::artifacts::tests`
  on both native OSes. In fresh disposable Minecraft 26.3 installations,
  check that macOS ARM selects the ARM JTracy/LWJGL jars, macOS Intel selects
  Intel jars, and Windows selects the matching architecture. Keep per-loader
  install and launch results for Vanilla, Fabric and Forge; a successful
  fixture matrix alone does not close the reported install failure.

- PLATFORM-03: run `cargo test --locked --lib verified_index_publication_and_reinstall_use_the_same_bytes`
  on Windows and macOS. Confirm one test runs, creates both the game index and
  URL cache, and accepts identical bytes on reinstall. This fixture needs no
  network server; keep the complete IO error if it fails.

- PLATFORM-04: for each remaining Verify Files failure, preserve the full error
  including the artifact path, typed phase and original OS IO error. Run
  `cargo test --locked --lib instance::download::artifacts::tests` and record
  the missing-parent/file and precommit revalidation regressions separately.

- PLATFORM-05, native Windows: run
  `cargo test --locked --lib utils::process_group::windows::tests -- --test-threads=1`.
  Both job behavior tests and the controlled worker must pass. Repeat inside
  the intended GUI/CI host, including an existing outer job if applicable.
  During actual Forge/NeoForge processor cancellation and normal completion,
  all direct descendants must stop before pins are released and outputs are
  committed. Record the Java version, Windows filesystem and complete log.
  Job Object lifetime coverage does not certify filesystem/network sandboxing.

Record each native result as `PASS` / `FAIL` / `PENDING` with the commit,
filesystem, test names and evidence directory. Item 5 covers the original F02
contract. The release checks in items 5b and 6 have their own results.

## Common rules

- Work in a fresh clone or worktree at the commit under test. Record
  `git rev-parse HEAD`, `git status --porcelain=v1`, `rustc -vV`, `cargo -V`,
  the OS version, the filesystem type, and `sha256sum Cargo.lock` before and after.
  Any change to `Cargo.lock` means FAIL.
- Use a new empty directory for every run. Never reuse evidence directories.
- Never point the launcher at real instances, the real launcher config, the real
  SQLite database, or real credentials. Set a root override to a fresh temp directory.
- Do not log `CURSEFORGE_API_KEY` or any other credential.
- Unset `DATABASE_URL`, `CURSEFORGE_API_KEY` and `SONATA_TEST_CONTROLLED_CHILD`
  unless an item says otherwise.

Isolated environment (bash; use the PowerShell equivalent on Windows):

```bash
repo=<path to checkout>
run=$(mktemp -d)
mkdir -p "$run"/{tmp,config,data,cache,cargo-cwd,evidence}
export TMPDIR="$run/tmp" XDG_CONFIG_HOME="$run/config" XDG_DATA_HOME="$run/data" \
       XDG_CACHE_HOME="$run/cache" SQLX_OFFLINE=true
unset DATABASE_URL CURSEFORGE_API_KEY SONATA_TEST_CONTROLLED_CHILD
cd "$run/cargo-cwd"
```

The Python platform runner is available again. To collect native core logs,
run `python "$repo/docs/verify-platform.py" --output "$run/native-core"`.
Use the commands in item 1 to run the full pipeline including Clippy.

## 1. Native Windows / macOS pipeline

- Host: native Windows 10 1607+ (NTFS) and macOS (APFS). Toolchain: stable Rust
  with the native target (MSVC or GNU on Windows; record which).
- Commands (each output tee'd into `$run/evidence/<step>.log`):
  `cargo fmt --manifest-path "$repo/Cargo.toml" -- --check`,
  `cargo check --manifest-path "$repo/Cargo.toml" --locked --all-targets`,
  `cargo test --manifest-path "$repo/Cargo.toml" --locked`,
  `cargo build --manifest-path "$repo/Cargo.toml" --locked`,
  `cargo clippy --manifest-path "$repo/Cargo.toml" --locked --all-targets`.
- Expected: all steps exit 0; test totals have 0 failed (Linux reference at
  `a8b3c97`: 665 lib + 2 CLI + 1 + 5 integration + 18 doctests, 1 ignored).
  Platform-gated tests (`cfg(windows)`, `cfg(unix)`) must appear in the output.
  Zero selected tests for a gate is not a PASS.
- Also confirm that these tests ran and passed: the Windows junction/reparse fixtures
  (`archive_extraction_declines_a_linked_output_directory`,
  `copy_replace_refuses_a_redirected_destination_directory`), the macOS held
  directory tests (`directory_publication_declines_a_changed_destination`),
  and cleanup/quarantine replay (`scratch_cleanup_preserves_a_replacement_directory`,
  `abandoned_scratch_cleanup_preserves_a_replacement`).
- Status rule: findings marked `PLATFORM VALIDATION PENDING` move only with PASS on
  both native OSes, or PASS on one plus an explicit note that the other is out of scope.

## 2. B02 on native Windows

- Host: native Windows, NTFS. Filter: `cargo test --locked --lib legacy`. Then
  run the full suite once.
- Expected: unique renamed/disabled legacy hardlinks are detached using physical
  identity (volume serial + 128-bit file ID). Ambiguous, missing, replaced or corrupt
  CAS cases are preserved and reported, not changed. All 18 B02 regressions PASS.
- Evidence: test log, plus `report.json` if the runner has been restored.
- Status: B02 stays `PARTIAL` either way. A PASS only removes "native Windows pending".

## 3. F04 / F07 / F14 / F15 / F22 native

- NTFS and APFS. Run the filtered tests `identity`, `legacy`, `path_key`,
  `ownership_`, and `portable`, then the full suite.
- Manual acceptance on an isolated root:
  - Case and normalization aliases of one file are not treated as two owners.
  - Coincident configured roots take each lock once.
  - After an injected SQL failure following a filesystem success, a restart
    finishes the replay or leaves the record unchanged, never half-applied.
  - A managed Java home registered on Windows round-trips as a portable relative
    path and launches a real `java.exe -version`.
  - A historical Windows SQLite fixture, built by you from a disposable install,
    upgrades without losing rows.
- Evidence: logs plus a copy of the disposable DB before and after (never a real DB).

## 4. F12 / F21 native

- Run the filtered tests `processor` and `process_pin` on Windows and macOS.
- Run `cargo test --locked --lib output_read_failure_after_exit_releases_both_processor_pins`.
  Expect one test to execute and pass on each OS. Verify that a result-read error
  is reported and both resources become eligible for cleanup after confirmed exit.
- Expected: processor output is truncated at its budget with one notice, and pipes
  do not deadlock. Known pre-spawn failures release every pin. Pins and scratch stay
  in place while a process's state is unknown (for example, the launcher is killed
  while a processor runs) and are collected only after the exit is confirmed.

## 5. Original F02 filesystem and processor contract

Use the same clean checkout and isolated environment as item 1. On every host,
expect the full suite to run and pass these tests.

- `recovery_refuses_replacement_after_verifying_published_bytes`
- `adoption_requires_the_verified_local_file_until_sql_completion`
- `deletion_intent_refuses_a_different_file_with_the_same_bytes`
- `replay_requires_the_original_generation_even_when_ownership_records_match`
- `workspace_cleanup_preserves_replacement_work_directory`
- `legacy_reopens_the_intent_and_recovers_only_the_published_file`
- `replay_rechecks_new_profile_roots_and_age_of_reimported_bytes`
- `process_exit_replays_every_home_and_archive_deletion_boundary`
- `asset_index_install_publication_matches_prepared_game_id_after_restart`
- `initialization_refuses_an_assets_objects_directory_redirect`
- `processor_output_requires_a_regular_file`
- `failed_reinstall_removes_new_generation_and_preserves_published_installation`
- `held_layout_recovery_refuses_a_replaced_content_store`
- `library_migration_rolls_back_if_the_confirmed_entry_changes_before_commit`
- `reconcile_preserves_the_binding_when_verified_relocation_changes`
- `legacy_publication_preserves_an_unconfirmed_predecessor_and_its_binding`
- `legacy_restart_completes_after_capture_or_publication`
- `scratch_sweep_keeps_payload_when_the_ownership_record_changes`
- `reinstall_preserves_the_profile_when_the_published_asset_index_changes`
- `asset_registration_preserves_rows_when_a_verified_placement_changes`
- `replay_preserves_a_different_java_home_with_the_same_owner_record`
- `partial_replay_preserves_a_different_file_with_the_original_marker`
- `recovery_requires_owned_java_home_and_keeps_an_unconfirmed_record`
- `recovery_replays_record_capture_before_and_after_publication`
- `staged_file_is_private_and_recovered_after_process_exit`
- `launch_preparation_extracts_only_a_verified_native_archive`
- `managed_install_rejects_an_archive_that_no_longer_matches_its_digest`

On Linux and macOS, also require
`open_beneath_follows_the_configured_anchor_but_not_owned_components`,
`directory_publication_declines_a_changed_destination`,
`scratch_cleanup_preserves_a_replacement_directory`,
`installation_keeps_the_assets_root_through_index_publication`,
`runtime_blob_store_keeps_the_admitted_libraries_directory`,
`crash_after_object_capture_restores_bytes_for_new_placement`,
`capture_restores_replacement_and_leaves_database_state_unchanged`,
`process_exit_replays_cas_alias_and_intent_captures`,
`cas_metadata_replay_keeps_both_files_when_the_alias_name_is_occupied`,
`reimport_keeps_the_original_intent_and_replays_the_new_object_identity`,
`legacy_intent_binding_remembers_the_authorized_object_across_restart`,
`collector_preserves_sql_when_the_planned_intent_record_changes`,
`partial_sweep_replays_data_and_marker_captures_after_process_exit`,
`partial_drop_capture_survives_process_exit`,
`scratch_capture_replays_both_the_tree_and_final_empty_directory`,
`recovery_accepts_an_owned_java_executable_alias_within_its_generation`,
`pending_download_capture_defers_asset_collection_until_the_scope_is_empty`,
`processors_receive_a_private_root_inside_the_installer_work_directory`,
`failed_forge_and_neoforge_output_validation_preserves_the_installed_profile` and
`reinstall_checks_declared_processor_outputs_at_profile_publication`.
On APFS, record the volume's case behavior and
`category_binding_respects_actual_case_behavior_of_the_volume`.

On Windows NTFS, require `windows_directory_chain_pins_the_configured_junction_target`,
`copy_replace_refuses_a_redirected_destination_directory`,
`archive_extraction_declines_a_linked_output_directory` and the case-behavior
test above. The chain test checks creation, no-clobber publication, removal
and release of the ancestor lock. Also run
`windows_handle_publication_moves_between_held_directories_without_clobbering`,
`windows_handle_replace_and_cleanup_preserve_a_linked_predecessor` and
`windows_verified_delete_blocks_renaming_the_open_file`.
Run `windows_archive_symlink_never_replaces_an_existing_entry` with
the full suite. Run the success test twice from disposable NTFS fixtures,
once with the symbolic-link privilege and once in Developer Mode with
a regular token without that privilege. Record the account mode.

```powershell
cargo test --locked --offline --lib windows_archive_symlink_uses_the_open_parent -- --ignored --nocapture
cargo test --locked --offline --lib recovery_accepts_an_owned_java_executable_alias_within_its_generation -- --ignored --nocapture
```

For SMB, use a writable disposable share
and run the separate PowerShell test.

```powershell
$env:SONATA_NATIVE_UNC_ROOT = '\\test-server\temporary-share'
cargo test --locked --offline --lib windows_directory_chain_pins_a_unc_root -- --ignored --nocapture
Remove-Item Env:SONATA_NATIVE_UNC_ROOT
```

Record the server filesystem and SMB configuration. An unavailable share,
a skipped test or zero matching tests leaves UNC pending. A junction in a
configured anchor may resolve to a regular directory. Reparse points in
launcher-owned components must be rejected or held by a proven relative
operation. Verify that in-place changes to reparse metadata cannot redirect
an operation before claiming the Windows guarantee.

Use the normal core install entry point with disposable instances for modern
Forge and NeoForge plus a profile without client processors. Confirm the
processor's private `ROOT` and working directory, validated declared outputs
and preservation of the previous installation after a failing processor.
Record the loader, version, Java runtime and stage reached. A successful
processor stage verifies that stage. A complete installation and game launch
are recorded under item 6. JVM filesystem and network isolation and
descendant containment are tracked separately from the original F02.

On `e61e9e59e8767a8bfafb59d471b280f5633b40ca`, the native Linux suite passed
with 734 successful tests and 5 ignored. Windows GNU completed check,
test linking and build. Native Windows NTFS/UNC and macOS APFS are pending.

On `3bb647a08d1f70952adac2b52ed7bcaf7f838718`, Linux passed 736 tests
with 5 ignored. Windows GNU compiled and linked the new tests.
The NTFS and UNC/SMB fixtures and the APFS fixtures remain pending.

On `53b40a1f837bf11f7b003a2bfba5a66ee0be3fff`, native Linux passed 742 tests
with 5 ignored. Windows GNU compiled and linked the suite. No native
Windows or macOS test results are available for this revision.

On `53b89366abf795ae8b67f672055e4a3854adc3da`, native Linux x86-64 passed fmt, all-target check, test,
build and Clippy. The suite recorded 752 successful tests and 5
ignored. Windows GNU completed check, test linking and build. Native Windows
NTFS/UNC and macOS APFS evidence is pending. The remediation journal links the
per-platform reports and the real Forge 47.4.0 and NeoForge 21.1.172 processor runs.

The recheck on `742bb30fb79ff284b5b921286e98e7b001db5af5` reopened F02 as
`OPEN / IMPLEMENTATION GAPS`. `embedded_tree_copy_excludes_completed_staging_metadata`
passed after the source tree was bound to its retained directory. Linux passed
753 tests with 5 ignored. Windows GNU compiled and linked the suite.

On `be77b718ca873462372f7a966304d58af2bf47b7`, processor output verification reached the profile commit and
native archive extraction used the verified open file. Both service-level
regressions passed. Linux passed 756 tests with 5 ignored. Windows
GNU compiled and linked the suite. F02 is `FIXED / PLATFORM VALIDATION PENDING`.

For `FIXED / VERIFIED`, record the exact revision, filesystem and executed test
names for Windows NTFS, Windows UNC/SMB and macOS APFS. Record the processor
fixture results on each host.

## 5a. B01 native and GUI build

- Native Windows (NTFS) and macOS (APFS): run
  `cargo test --locked --lib -- concurrency_observation --ignored --nocapture --test-threads=1`.
  On Windows the module is `cfg(unix)` today, so first record that it was
  not compiled; native Windows evidence for B01 then comes from item 1's
  junction/reparse fixtures.
- Expected on macOS: the control reports at least one repeat outside the root,
  every held-directory scenario reports `0/7`, and every repeat has completed
  work inside the root.
- GUI: build the GUI snapshot (with patches 01–05) against core commit
  `623e725` or later. Expected: it compiles, and no use of
  `utils::files::{child, atomic_write}` or `utils::download::transfer::{download, place}`
  turns up. If any does, record FAIL and report it; do not restore the
  exports silently.
- Status rule: B01 moves from `PLATFORM VALIDATION PENDING` to `VERIFIED` only
  with this item and item 1 PASS on both native OSes.

## 5b. Separate Linux JVM confinement compatibility

On a Linux host with Landlock ABI 3 or later, follow the isolated install
workflow for legacy Forge 1.12.2, modern Forge 1.20.x and NeoForge 1.21.x.
Record required writable locations and processor failures. On a host without
the required Landlock support, verify a typed `ProcessorConfinementUnavailable`
before launch. Record cancellation and the processor lifecycle separately.
These results track JVM confinement compatibility.

## 6. Clean install → prepare → launch

- Isolated root, DB and profile. For vanilla, Fabric/Quilt, Forge and NeoForge,
  record the loader, version, Java runtime, OS and result.
- Expected: launch reaches the main menu. Closing the game normally ends the
  operation as completed.

## 7. Content recovery (GUI snapshot with patches 01–05)

- Expected:
  - The pending list shows unfinished journals.
  - Retry succeeds after you move the conflicting file aside.
  - Confirmed abandon removes only the selected journal and its leases, and every
    file stays byte-identical (compare SHA-256 before and after).
  - A normal GUI close with a live game waits for shutdown and does not kill the game.
  - `Stop games` stops it explicitly.

## 8. Live JVMs and descendants

- Expected: detecting Java on PATH works on every OS. Pins for game and installer
  JVMs and their descendants are held while they run and released after a
  confirmed exit. Retention GC never collects a runtime in use.

## 9. Live providers

- Modrinth: already PASS on Linux; repeat on each native OS.
- CurseForge: run only by you, with `CURSEFORGE_API_KEY` set in the shell and not
  written to any log. Expected: search, exact release and dependency resolution
  succeed. Keep `MissingCurseForgeKey` without a key.

## 10. Hosted CI

- The workflow's runner and tests are available. Native hosted results remain
  pending. Record each OS result once the workflow executes on the revision
  under review.

## 11. Power-loss

- Not promised. The contract covers only process-crash recovery. Any power-loss
  experiment is a separate step you agree to, outside the release gate.

## Result table

| Item | Host / OS / FS | Commit | Result | Evidence dir | Date |
|---|---|---|---|---|---|
| 1 Windows | | | PENDING | | |
| 1 macOS | | | PENDING | | |
| 2 | | | PENDING | | |
| 3 | | | PENDING | | |
| 4 | | | PENDING | | |
| 5 Linux filesystem / processor fixtures | Linux x86-64 | `7790a948062ad46a23fb8a5cb452553d3c23d447` | Pipeline PASS, F02 remains open | `/tmp/launcher-f02-evidence` | 2026-11-22 |
| 5 native Windows NTFS / SMB | | | PENDING | | |
| 5 native macOS APFS | | | PENDING | | |
| 5a | | | PENDING | | |
| 5b | | | PENDING | | |
| 6 | | | PENDING | | |
| 7 | | | PENDING | | |
| 8 | | | PENDING | | |
| 9 | | | PENDING | | |
| 10 | | | PENDING | | |


## Linux inherited process group acceptance

Run `cargo test --locked --lib utils::process_group::linux::tests` and the complete Forge processor suite. Require three selected focused tests and zero failures. The controlled descendant must remain in the processor group, ordinary helper work must complete, and preparing a processor must not restrict the launcher itself. Run real supported installer/JVM profiles separately to check compatibility. Kernel policy installation failure must stop the processor and preserve the previous installation. Keep the tested revision and logs. These Linux results do not close macOS lifetime containment or abrupt-launcher-exit cleanup.
## MACOS-SANDBOX native acceptance

Use the integrated strict-confinement build. Run the complete Cargo pipeline and additionally select `utils::process_confinement::macos::tests` with `--nocapture --test-threads=1`. Portable policy tests must pass; on native macOS, `native_seatbelt_allows_approved_inputs_and_outputs_and_denies_network_and_other_files` must execute and pass. Zero selected native tests is not PASS.

Expected: approved runtime/classpath inputs and staging outputs remain usable; unrelated fixture data remains unchanged and unreadable; TCP, UDP and Unix-socket access is denied; a child keeps the same policy. Save the native OS/build/architecture, selected test names, results and full logs. Then verify real supported Forge and NeoForge processors with the intended JDKs, cancellation and failed reinstall preserving the old profile. Unavailable Seatbelt helper or rejected profile must be visible as refusal, never an unconfined install. The helper is deprecated, so every supported macOS version needs this acceptance. Process-group lifetime and native JVM compatibility have separate results.


### Optional macOS single-process acceptance

Only enable this policy for explicitly supported pure-JVM processor scope. Native `native_single_process_policy_preserves_threads_and_session_ownership` must pass: ordinary JVM/Rust threads continue working, the process stays the session owner, OS child creation is refused. General processors needing external programs require a different supported contract and must not be silently reclassified. Save the selected policy along with native OS, JDK, loader and processor results. This optional implementation is not native PASS and is not automatically enabled for every loader.


### Linux namespace-boundary acceptance

Run `cargo test --locked --lib utils::process_group::linux::tests`: require four selected tests and no failures. The inherited policy must preserve the original group while rejecting namespace changes, and ordinary helper exec plus thread creation must still complete. The policy-decision regression must pass independently of the host's namespace permissions. Then run the full Forge suite and supported real JVM/installer profiles on each target architecture. Preserve revision and logs; an x86-64 result does not stand in for ARM runtime evidence.
### Native macOS captured pipes and opt-in JVM

Both native worker tests must capture their expected stdout and stderr markers; a successful exit without output is insufficient. Run the separate real JVM check only with a concrete JDK `bin/java` (not `/usr/bin/java` selector):

```bash
SONATA_TEST_MACOS_JAVA=/absolute/path/to/jdk/Contents/Home/bin/java \
  cargo test --locked --lib native_opt_in_java_version_preserves_captured_output \
  -- --ignored --nocapture --test-threads=1
```

One selected test must pass, exercising ordinary and optional single-process profiles. Retain JDK version/vendor/architecture and captured logs; no native PASS is inferred from the portable policy-builder tests. Missing environment input fails explicitly, rather than silently skipping and claiming JVM validation.

Note: production macOS confinement defaults to the user-selected **compatible mode** (child processes allowed inside the same Seatbelt policy); optional single-process mode is not enabled by default, and macOS descendant group/session escape remains explicitly unclosed under compatible mode.


## Windows LPAC confinement and crash-time profile cleanup acceptance (`2776647`)

Use the integrated revision containing `2776647` or later on native Windows 10/11 (NTFS). Run the full verification runner (`python docs/verify-platform.py --output $evidence`) and explicitly verify that these targeted test suites execute with zero failures and non-zero selected counts:

```powershell
cargo test --locked --lib utils::process_confinement::windows::tests -- --nocapture --test-threads=1
cargo test --locked --lib utils::process_confinement::windows_identity::tests -- --nocapture --test-threads=1
cargo test --locked --lib utils::process_confinement::lpac_cleanup::tests -- --nocapture --test-threads=1
cargo test --locked --lib modloader::forge::processor::retention_tests -- --nocapture --test-threads=1
```

Expected acceptance criteria:
- `native_lpac_allows_only_staged_and_writable_inputs_and_releases_after_job_exit` passes: staged runtime/classpath inputs are readable and read-only, writable `work`/`maven` roots accept writes, unrelated files and TCP connections are denied, ambient `PATH` is absent, and both the staging directory and AppContainer profile are removed after confirmed job exit.
- `preparation_rolls_back_owned_staging_after_missing_input` and `writable_hard_links_are_rejected_before_profile_creation` pass without leaving `.sonata-lpac-*` leftovers.
- `invalid_staged_executable_releases_both_processor_pins` passes: a failed confined spawn releases both generation and Java child pins and cleans up staging.
- `utils::process_confinement::lpac_cleanup::tests` (6 tests) pass: dead orphaned `.sonata-lpac-*` directories delete their OS profile before removing the staging tree, while live/pinned/malformed entries fail closed.
- Run a real Forge/NeoForge installation with a real Windows JDK and confirm installation completes, unrelated host files/network remain blocked, cancellation stops descendants cleanly, and failed runs preserve any previous installation. Retain OS build, filesystem, JDK version/architecture, and complete logs.
