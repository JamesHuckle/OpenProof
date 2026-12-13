#!/bin/bash
# Tests how run.sh starts the VM and reports the check's outcome, with a stand-in for tart,
# so it runs anywhere with bash and perl: bash tests/macos-vm/run.tests.sh
cd "$(dirname "$0")"; export FAKE=$(mktemp -d); trap 'rm -rf "$FAKE"' EXIT
cat > "$FAKE/tart" <<'EOF'
#!/bin/bash
echo "$*" >> "$FAKE/log"
case "$*" in
  run*) touch "$FAKE/up"; while [ -f "$FAKE/up" ]; do sleep 0.1; done;;
  stop*) rm -f "$FAKE/up";;
  "exec windock-test true") [ -f "$FAKE/up" ];;
  "exec -i"*) cat > /dev/null;;
  *hidden-card-check*) exit "$CHECK_EXIT";;
esac
EOF
chmod +x "$FAKE/tart"; touch "$FAKE/openproof" "$FAKE/log"; export PATH="$FAKE:$PATH"; failed=0
expect() { # <name> <wanted exit> <wanted log pattern> [unwanted log pattern]
  local code=$?; grep -q "$3" "$FAKE/log" && ! grep -q "${4:-^never$}" "$FAKE/log" && [ $code = $2 ] \
    && echo "ok: $1" || { echo "FAIL: $1 (exit $code)"; failed=1; }; : > "$FAKE/log"; }
touch "$FAKE/up"; CHECK_EXIT=0 bash run.sh "$FAKE/openproof" > /dev/null; expect "VM up, check passes: exit 0, VM left alone" 0 hidden-card '^run\|^stop'
touch "$FAKE/up"; CHECK_EXIT=1 bash run.sh "$FAKE/openproof" > /dev/null; expect "check fails: exit 1" 1 hidden-card '^run'
rm -f "$FAKE/up"; CHECK_EXIT=0 bash run.sh "$FAKE/openproof" > /dev/null; expect "VM down: started, checked, stopped" 0 '^stop'
exit $failed
