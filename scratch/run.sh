#!/usr/bin/env bash
set -uo pipefail
new="the_node_refused a_first_cancel a_send_left_alone"
near="apart a_send_the_live a_send_left_alone a_revived a_later_attempt fail_needs refused_unknown an_outcome_pass a_second_final"
service() { cargo +1.96.0 test -p fbx-custody-service --locked --test withdrawals -- "$@" 2>&1; }
say() { echo "$*" | tee -a "$GITHUB_STEP_SUMMARY"; }
clean() { git checkout -q HEAD -- crates; }
show() { grep -E "^error|^test |panicked at|^test result" -A6 "$1" | cut -c1-1800; }
case "$1" in
  red)
    git checkout -q "$2" -- crates || exit 1
    # shellcheck disable=SC2086
    service $new >red.log; show red.log; say "red at $2: $(grep '^test result' red.log)"
    grep -q '^test result: FAILED. 0 passed; 5 failed' red.log
    ;;
  mutants)
    left=0; n=0
    mapfile -t names < <(python3 scratch/mutate.py list)
    for name in "${names[@]}"; do
      n=$((n + 1)); [ $((n % 8)) = "$2" ] || continue
      clean; python3 scratch/mutate.py "$name" || { left=1; say "NOT applied: $name"; continue; }
      # shellcheck disable=SC2086
      service $near >m.log
      echo "=== $name"; show m.log | grep -v ' ok$' | head -70
      say "mutant $name: $(grep '^test [a-z_]* .*FAILED' m.log | sed 's/^test //; s/ \.\.\. FAILED//' | sort | tr '\n' ' ')"
      grep -q '^test [a-z_]* .*FAILED' m.log || { left=1; say "SURVIVED or did not build: $name"; }
    done
    clean; exit "$left"
    ;;
  lint)
    cargo +1.96.0 fmt --all --check || exit 1
    cargo +1.96.0 clippy --workspace --all-targets --locked -- -D warnings || exit 1
    cargo +1.96.0 clippy -p fbx-custody-service -p fbx-custody-manual --lib --no-default-features --locked -- -D warnings || exit 1
    RUSTDOCFLAGS="-D warnings" cargo +1.96.0 doc --workspace --no-deps --locked || exit 1
    cargo +1.96.0 test -p fbx-custody-node --locked >n.log 2>&1 || { show n.log; exit 1; }
    # shellcheck disable=SC2086
    service $near >g.log; show g.log
    ! grep -qE "FAILED|^error" g.log
    ;;
  repeat)
    failed=0
    for i in $(seq "$2"); do
      # shellcheck disable=SC2086
      service $new >r.log || { failed=$((failed + 1)); echo "--- run $i"; grep -E "^error|FAILED|panicked at" -A6 r.log | cut -c1-3000; }
    done
    say "repeat: $2 runs, $failed failed; last: $(grep '^test result' r.log | tr '\n' ' ')"
    [ "$failed" = 0 ]
    ;;
esac
