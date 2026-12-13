# Hidden card check (macOS VM)

Checks that a hidden suggestion card leaves nothing on screen. Before the fix, a hidden card was only moved to (-32000, -32000); the next display change (wake, a second screen) put it back where it was last shown, invisible but taking the mouse over every app.

Run from the host Mac, never on a real desktop (the check changes the display mode inside the VM):

```
tests/macos-vm/run.sh target/release/openproof
```

It starts the `windock-test` Tart VM if it is not running (and stops it afterwards only then), copies this folder and the binary in, builds the two Swift helpers when they are missing or older than their `.swift` files, and runs `hidden-card-check.sh` with a 600 s limit. The exit code is 0 only on `PASS`: `CYCLES: 200 of 200`, `DISPLAY CHANGE: 5 of 5`, `REPAINT: 20 of 20`; otherwise it prints `FAIL:` and the parts that failed.

How `run.sh` reports its outcome is tested without a Mac, with a stand-in for `tart`: `bash tests/macos-vm/run.tests.sh`.
