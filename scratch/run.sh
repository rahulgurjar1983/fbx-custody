#!/usr/bin/env bash
set -uo pipefail
old="a_pause_during a_rail_state_without"
new="a_payment_the_node a_recorded a_closing_rail too_little a_removed_destination"
text="a_removal_page a_stopped a_removed_destination a_rail_state_without a_paused_rail_gets a_pause_page a_pause_read a_refused_broadcast"
service() { cargo +1.96.0 test -p fbx-custody-service --locked --test withdrawals -- "$@" 2>&1; }
adapter() { cargo +1.96.0 test -p fbx-custody-manual --locked --test session -- "$@" 2>&1; }
say() { echo "$*" | tee -a "$GITHUB_STEP_SUMMARY"; }
clean() { git checkout -q HEAD -- crates; }
show() { grep -E "^error|^test |panicked at|^test result" -A4 "$1" | cut -c1-1800; }
case "$1" in
  red)
    git fetch -q origin "$2" || true
    git checkout -q "$2" -- crates || exit 1
    # shellcheck disable=SC2086
    { adapter $new; echo "exit $?"; service $text; echo "exit $?"; } >red.log
    show red.log; say "red at $2: $(grep -E '^test result|^exit' red.log | tr '\n' ' ')"
    clean; [ "$(grep -c '^exit 101' red.log)" = 2 ]
    ;;
  mutants)
    left=0; n=0
    mapfile -t names < <(python3 scratch/mutate.py list)
    for name in "${names[@]}"; do
      n=$((n + 1)); [ $((n % 6)) = "$2" ] || continue
      clean; python3 scratch/mutate.py "$name" || { left=1; say "NOT applied: $name"; continue; }
      # shellcheck disable=SC2086
      case "$name" in
        text_*) { adapter $old $new; service $text; } >m.log ;;
        *) adapter $old $new >m.log ;;
      esac
      echo "=== $name"; show m.log | grep -v ' ok$' | head -70
      say "mutant $name: $(grep '^test [a-z_]* .*FAILED' m.log | sed 's/^test //; s/ \.\.\. FAILED//' | sort | uniq -c | tr '\n' ' ')"
      grep -q '^test [a-z_]* .*FAILED' m.log || { left=1; say "SURVIVED or did not build: $name"; }
    done
    clean; exit "$left"
    ;;
  lint)
    cargo +1.96.0 fmt --all --check || exit 1
    cargo +1.96.0 clippy --workspace --all-targets --locked -- -D warnings || exit 1
    cargo +1.96.0 clippy -p fbx-custody-service -p fbx-custody-manual --lib --no-default-features --locked -- -D warnings || exit 1
    RUSTDOCFLAGS="-D warnings" cargo +1.96.0 doc --workspace --no-deps --locked || exit 1
    RUSTDOCFLAGS="-D warnings" cargo +1.96.0 doc --workspace --no-deps --locked --features fbx-custody-service/hot-wallet || exit 1
    # shellcheck disable=SC2086
    { adapter $old $new; service $text; } >g.log; show g.log
    ! grep -qE "FAILED|^error" g.log
    ;;
  repeat)
    failed=0
    for i in $(seq "$2"); do
      # shellcheck disable=SC2086
      { adapter $new && service a_removal_page a_stopped; } >r.log || { failed=$((failed + 1)); echo "--- run $i"; grep -E "^error|FAILED|panicked at" -A6 r.log | cut -c1-3000; }
    done
    say "repeat: $2 runs, $failed failed; last: $(grep '^test result' r.log | tr '\n' ' ')"
    [ "$failed" = 0 ]
    ;;
esac
