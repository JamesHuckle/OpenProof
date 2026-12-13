#!/bin/bash
# Usage: tests/macos-vm/run.sh <openproof binary>. Runs on the host Mac, never inside the VM.
# Starts the windock-test VM if it is not running, copies this folder and the binary in, builds the
# Swift helpers when missing or out of date, runs hidden-card-check.sh and exits with its code.
# Stops the VM afterwards only if it started it.
BIN=${1:?usage: tests/macos-vm/run.sh <openproof binary>}; DIR=$(cd "$(dirname "$0")" && pwd)
[ -f "$BIN" ] || { echo "FAIL: no openproof binary at $BIN"; exit 1; }
vm_up() { tart exec windock-test true >/dev/null 2>&1; }
started=
stop_vm() { [ -z "$started" ] || tart stop windock-test >/dev/null 2>&1 || true; }
trap stop_vm EXIT
if ! vm_up; then
  echo "starting windock-test"
  tart run windock-test --no-audio --no-graphics >/dev/null 2>&1 & started=$!
  deadline=$((SECONDS+120))
  until vm_up; do [ $SECONDS -lt $deadline ] || { echo "FAIL: windock-test not ready after 120 s"; exit 1; }; sleep 2; done
fi
tar -c -C "$DIR" . | tart exec -i windock-test bash -c 'mkdir -p /tmp/opt && tar -x -C /tmp/opt' \
  && tart exec -i windock-test bash -c 'cat > /tmp/opt/openproof && chmod +x /tmp/opt/openproof' < "$BIN" \
  || { echo "FAIL: could not copy the check and the binary into windock-test"; exit 1; }
tart exec windock-test bash -c 'cd /tmp/opt && for h in window-bounds-of-pid display-mode-flip; do
  [ -x $h ] && [ ! $h.swift -nt $h ] || swiftc -O $h.swift -o $h || exit 1; done' \
  || { echo "FAIL: could not build the Swift helpers in windock-test"; exit 1; }
perl -e 'alarm 600; exec @ARGV' tart exec windock-test bash -c 'cd /tmp/opt && bash hidden-card-check.sh ./openproof'
code=$?; [ $code = 142 ] && echo "FAIL: the check took over 600 s"
exit $code
