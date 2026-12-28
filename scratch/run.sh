#!/usr/bin/env bash
set -uo pipefail
new="a_paused_rail a_refused_broadcast a_pause_read a_pause_page"
suite() { cargo +1.96.0 test -p fbx-custody-service --locked --test withdrawals -- "$@" 2>&1; }
say() { echo "$*" | tee -a "$GITHUB_STEP_SUMMARY"; }
clean() { git checkout -q HEAD -- crates; }
case "$1" in
  red)
    git fetch -q origin "$2" 2>/dev/null; git checkout -q "$2" -- crates || exit 1
    # shellcheck disable=SC2086
    suite $new >red.log; code=$?
    grep -E "^error|^test |panicked at" -A3 red.log | cut -c1-1500
    say "red at $2: exit $code: $(grep '^test result' red.log)"
    clean; [ "$code" = 101 ]
    ;;
  mutants)
    left=0; n=0
    mapfile -t names < <(python3 scratch/mutate.py list)
    for name in "${names[@]}"; do
      n=$((n + 1)); [ $((n % 6)) = "$2" ] || continue
      clean; python3 scratch/mutate.py "$name" || { left=1; continue; }
      # shellcheck disable=SC2086
      suite $new a_lost_lease >m.log; code=$?
      echo "=== $name exit $code"; grep -E "^error|^test .*FAILED|panicked at" -A4 m.log | cut -c1-900 | head -60
      say "mutant $name: exit $code: $(grep '^test a.*FAILED' m.log | sed 's/^test //; s/ \.\.\. FAILED//' | tr '\n' ' ')"
      if python3 scratch/mutate.py equivalent "$name"; then
        [ "$code" = 0 ] && say "equivalent, survives as expected: $name" || { left=1; say "NOT equivalent: $name"; }
      else
        grep -q '^test a.*FAILED' m.log || { left=1; say "SURVIVED or did not build: $name"; }
      fi
    done
    clean; exit "$left"
    ;;
  lint)
    cargo +1.96.0 fmt --all --check || exit 1
    cargo +1.96.0 clippy --workspace --all-targets --locked -- -D warnings || exit 1
    cargo +1.96.0 clippy -p fbx-custody-service -p fbx-custody-manual --lib --no-default-features --locked -- -D warnings || exit 1
    RUSTDOCFLAGS="-D warnings" cargo +1.96.0 doc -p fbx-custody-service --no-deps --locked || exit 1
    RUSTDOCFLAGS="-D warnings" cargo +1.96.0 doc -p fbx-custody-service --no-deps --locked --features fbx-custody-service/hot-wallet || exit 1
    ;;
  repeat)
    failed=0
    for i in $(seq "$2"); do
      # shellcheck disable=SC2086
      suite $new >r.log || { failed=$((failed + 1)); echo "--- run $i"; grep -E "^error|FAILED|panicked at" -A6 r.log | cut -c1-3000; }
    done
    say "repeat: $2 runs, $failed failed; last: $(grep '^test result' r.log)"
    [ "$failed" = 0 ]
    ;;
esac
