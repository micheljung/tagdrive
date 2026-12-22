#!/usr/bin/env bash
# Asserts that every acceptance criterion AC1–AC28 (plan §1) and the extra gates of verification step V4 map to at
# least one verifier that exists in the repository: a test function, an e2e spec, a script, an xtask or a CI job.
# Prints the mapping and fails listing every missing entry. `cargo test --workspace`, Playwright and the CI jobs then
# run them; this script guards against a criterion silently losing its test (renamed, deleted or never written).
#
# Entry kinds:
#   fn:<name>               a Rust `fn <name>` in crates/ or xtask/
#   fnprefix:<prefix>       at least one Rust `fn <prefix>…`
#   file:<path>             file exists
#   grep:<path>:<regex>     file contains an (extended) regex match
#   job:<workflow>:<job>    a job of .github/workflows/<workflow>
#   gh:<description>        external GitHub state (checked only when `gh` is authenticated, else reported)
set -euo pipefail
cd "$(dirname "$0")/.."

MAP='
1  fn:ac01_cdc_blocks_stored_under_blake3 fn:golden_vectors fn:sizes_within_bounds
2  fn:ac02_cross_user_dedup_single_copy fn:ac02_no_cross_user_existence_leak fn:ac02_put_response_identical_new_vs_existing fn:ac02_aborted_put_grants_no_possession
3  fn:ac03_one_mib_edit_transfers_under_5pct fn:ac03_pull_after_remote_edit_fetches_under_5pct
4  file:xtask/src/rss.rs grep:.github/workflows/ci.yml:cargo\sxtask\srss\sidle job:ci.yml:rss
5  file:xtask/src/transfer.rs grep:.github/workflows/ci.yml:cargo\sxtask\srss\stransfer-2g job:ci.yml:rss-heavy job:nightly.yml:rss-heavy
6  fn:ac06_gc_removes_unreferenced fn:ac06_gc_keeps_shared_blocks fn:ac06_gc_concurrent_upload_stress fn:ac06_lease_expiry_then_commit_reports_missing fn:ac06_download_during_overwrite fn:ac06_crash_mid_put_not_reported_present
7  fn:ac07_folder_file_crud_single_parent fn:ac07_move_cycle_rejected fn:ac07_trashed_parent_rejected
8  fn:ac08_label_crud_and_assignment
9  fn:ac09_label_view_and_semantics fn:ac09_label_view_or_mode
10 fn:ac10_trash_list_restore_empty fn:ac10_restore_conflict_autosuffix fn:ac10_restore_parent_gone_goes_to_root fn:ac10_restore_keeps_labels fn:ac10_purge_parent_with_nested_trash_root fn:ac10_retention_purge
11 fn:ac11_name_conflict_policy fn:ac11_invalid_names fn:golden_casefold
12 fn:ac12_oidc_login_jit_provisioning fn:ac12_oidc_rejects_tampered fn:ac12_callback_without_binding_cookie_rejected fn:ac12_return_to_external_rejected fn:ac12_session_rotated_on_login fn:keycloak_login_jit_admin job:nightly.yml:keycloak
13 fn:ac13_default_quota_on_first_login
14 fn:ac14_admin_from_claim fn:ac14_non_admin_forbidden fn:ac14_bearer_cannot_admin file:web/e2e/admin.spec.ts
15 fn:ac15_quota_rejected_at_commit fn:ac15_manifest_size_mismatch_rejected fn:ac15_pending_bytes_capped fn:ac15_pending_bytes_stable_under_retry_and_overlap fn:ac15_pending_recomputed_on_startup
16 fn:ac16_usage_includes_trash grep:web/e2e/drive.spec.ts:[Uu]sage\sbar
17 fn:ac17_block_protocol_end_to_end fn:ac17_hash_mismatch_rejected fn:ac17_commit_atomic_under_fault fn:ac17_idempotent_retry
18 fn:ac18_block_fetch fn:ac18_range_requests fn:ac18_content_disposition_unicode
19 fn:ac19_change_feed_all_kinds fn:ac19_feed_isolated_per_user fn:ac19_cursor_pagination_and_expiry fn:ac19_longpoll_no_lost_wakeup fn:ac19_resync_converges
20 fn:ac20_stale_base_revision_409 fn:ac20_if_match_412 fn:ac21_cli_conflict_copy
21 fn:ac21_cli_upload_download_pull fn:ac21_cli_conflict_copy fn:ac21_openapi_up_to_date
22 fn:ac22_spa_served_from_binary
23 file:web/e2e/drive.spec.ts fn:ac23_upload_session_resume_after_abort fn:ac23_concurrent_patch_rejected fn:ac23_offset_mismatch_rejected fn:ac23_complete_parent_trashed fn:ac23_complete_survives_restart fn:ac23_idempotent_create_then_single_commit fn:ac23_completion_panic_marks_failed
24 file:web/e2e/admin.spec.ts
25 gh:repository_micheljung/tagdrive_is_PUBLIC_with_default_branch_main
26 file:scripts/check-license.sh grep:.github/workflows/ci.yml:scripts/check-license\.sh
27 job:ci.yml:lint job:ci.yml:test job:ci.yml:web job:ci.yml:e2e job:ci.yml:rss job:ci.yml:rss-heavy job:ci.yml:docker job:nightly.yml:rss-heavy job:nightly.yml:keycloak
28 file:scripts/docker-smoke.sh file:Dockerfile grep:Dockerfile:AS\smock-idp grep:.github/workflows/ci.yml:scripts/docker-smoke\.sh job:ci.yml:docker
V4 fn:ac_authz_matrix fnprefix:ac_auth_ fn:ac_metrics_exposed fn:ac_logs_no_secrets
'

RUST_SOURCES=(crates xtask)

check() {
  local entry=$1 kind=${1%%:*} rest=${1#*:}
  case $kind in
    fn) grep -rqE --include='*.rs' "fn ${rest}\b" "${RUST_SOURCES[@]}" ;;
    fnprefix) grep -rqE --include='*.rs' "fn ${rest}[a-z0-9_]*\b" "${RUST_SOURCES[@]}" ;;
    file) [ -f "$rest" ] ;;
    grep)
      local path=${rest%%:*} re=${rest#*:}
      [ -f "$path" ] && grep -qE "$re" "$path"
      ;;
    job)
      local wf=${rest%%:*} job=${rest#*:}
      [ -f ".github/workflows/$wf" ] && grep -qE "^  ${job}:\s*$" ".github/workflows/$wf"
      ;;
    gh)
      if command -v gh >/dev/null 2>&1 && gh auth status >/dev/null 2>&1; then
        local out
        out=$(gh repo view micheljung/tagdrive --json visibility,defaultBranchRef \
          -q '.visibility + " " + .defaultBranchRef.name' 2>/dev/null) || return 1
        [ "$out" = "PUBLIC main" ]
      else
        echo "    (external, not checked: gh not authenticated — verify with plan step V1)" >&2
        return 0
      fi
      ;;
    *) echo "ac-coverage: unknown entry kind in $entry" >&2; return 1 ;;
  esac
}

missing=()
covered=0
while read -r ac entries; do
  [ -n "${ac:-}" ] || continue
  ok=0
  for e in $entries; do
    if check "$e"; then
      ok=$((ok + 1))
    else
      missing+=("AC$ac: $e")
    fi
  done
  printf 'AC%-3s %2d verifier(s) present\n' "$ac" "$ok"
  [ "$ok" -gt 0 ] && covered=$((covered + 1))
done <<<"$MAP"

# Verifiers must not be disabled: no `#[ignore]`, no `.only`, no skipped test declarations (`test.skip('name', …)`).
# Conditional environment gates (`test.skip(!KEYCLOAK_URL, 'reason')`) are allowed.
if grep -rnE --include='*.rs' '#\[ignore' crates xtask; then
  missing+=("#[ignore] attribute found (see above)")
fi
if grep -rnE "\b(test|describe|it)\.only\(|\b(test|describe|it)\.skip\(\s*(['\"\`]|\))" web/e2e web/src 2>/dev/null; then
  missing+=("disabled web test (.only / skipped declaration) found (see above)")
fi

if [ ${#missing[@]} -gt 0 ]; then
  echo "ac-coverage: ${#missing[@]} missing verifier(s):" >&2
  printf '  - %s\n' "${missing[@]}" >&2
  exit 1
fi
echo "ac-coverage: OK ($covered rows, every listed verifier present)"
