#!/usr/bin/env bash
set -uo pipefail
new="an_exchange_restart a_dead_monitor a_pause a_sick_instance a_suspension"
all="$new a_blocked a_dead_supervisor a_supervisor a_standby another_leases a_new_run"
suite() { cargo +1.96.0 test -p fbx-custody-service --locked --test service -- "$@" 2>&1; }
say() { echo "$*" | tee -a "$GITHUB_STEP_SUMMARY"; }
clean() { git checkout -q HEAD -- crates check; }
case "$1" in
  red)
    git checkout -q "$2" -- crates
    cargo +1.96.0 test -p fbx-custody-service --locked --test service --no-fail-fast >red.log 2>&1
    code=$?
    grep -E "^test .*FAILED|^test result|panicked at" -A1 red.log
    say "red at $2: exit $code: $(grep -c '^test .*FAILED' red.log) failed; $(grep '^test result' red.log)"
    clean
    [ "$code" = 101 ] || exit 1
    ;;
  mutants)
    left=0; n=0
    mapfile -t names < <(python3 scratch/mutate.py list)
    for name in "${names[@]}"; do
      n=$((n + 1)); [ $((n % 3)) = "$2" ] || continue
      clean; python3 scratch/mutate.py "$name" || { left=1; continue; }
      # shellcheck disable=SC2086
      reds=0
      for _ in 1 2 3; do suite $all >m.log; code=$?; grep -q "^test .*FAILED" m.log && reds=$((reds + 1)); done
      echo "=== $name exit $code"; grep -E "^error|^test .*FAILED|panicked at" -A2 m.log | head -60
      say "mutant $name: red $reds of 3, exit $code: $(grep '^test a.*FAILED' m.log | sed 's/^test //; s/ \.\.\. FAILED//' | tr '\n' ' ')"
      [ "$reds" = 3 ] || { left=1; say "SURVIVED or did not build: $name"; }
    done
    clean; exit "$left"
    ;;
  lint)
    cargo +1.96.0 fmt --all --check || exit 1
    cargo +1.96.0 clippy -p fbx-custody-service -p fbx-custody-manual --all-targets --locked -- -D warnings || exit 1
    cargo +1.96.0 clippy -p fbx-custody-service -p fbx-custody-manual --lib --no-default-features --locked -- -D warnings || exit 1
    RUSTDOCFLAGS="-D warnings" cargo +1.96.0 doc -p fbx-custody-service --no-deps --locked || exit 1
    RUSTDOCFLAGS="-D warnings" cargo +1.96.0 doc -p fbx-custody-service --no-deps --locked --features fbx-custody-service/hot-wallet || exit 1
    # shellcheck disable=SC2086
    suite $all; exit $?
    ;;
  repeat)
    failed=0
    for i in $(seq "$2"); do
      # shellcheck disable=SC2086
      suite $all >r.log || { failed=$((failed + 1)); echo "--- run $i"; grep -E "FAILED|panicked at" -A3 r.log; }
    done
    say "repeat: $2 runs of the supervisor's tests, $failed failed; last: $(grep '^test result' r.log)"
    [ "$failed" = 0 ]
    ;;
  hook)
    cp scratch/panics.rs crates/fbx-custody-service/tests/panics.rs
    cp scratch/supervisor-hook-off.rs crates/fbx-custody-service/src/supervisor.rs
    timeout 600 cargo +1.96.0 test -p fbx-custody-service --locked --test panics >h.log 2>&1; code=$?
    grep -E "^error|FAILED|panicked at" -A4 h.log
    say "hook off: exit $code; $(grep '^test result' h.log)"
    grep -q "^test .*FAILED" h.log || exit 1
    cp scratch/supervisor-hook-on.rs crates/fbx-custody-service/src/supervisor.rs
    cargo +1.96.0 clippy -p fbx-custody-service --all-targets --locked -- -D warnings || exit 1
    failed=0
    for _ in $(seq "$2"); do
      timeout 600 cargo +1.96.0 test -p fbx-custody-service --locked --test panics >h.log 2>&1 || { failed=$((failed + 1)); cat h.log; }
    done
    say "hook on: $2 runs, $failed failed; $(grep '^test result' h.log)"
    clean; [ "$failed" = 0 ]
    ;;
esac
