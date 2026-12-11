# Hidden card check (macOS VM)

Checks that a hidden suggestion card leaves nothing on screen. Before the fix, a hidden card was only moved to (-32000, -32000); the next display change (wake, a second screen) put it back where it was last shown, invisible but taking the mouse over every app.

Run in the macOS VM, never on a real desktop (it changes the display mode):

```
tart exec -i windock-test bash -c 'mkdir -p /tmp/opt && tar -x -C /tmp/opt' < <(tar -c -C tests/macos-vm . )
tart exec -i windock-test bash -c 'cat > /tmp/opt/openproof && chmod +x /tmp/opt/openproof' < target/release/openproof
tart exec windock-test bash -c 'cd /tmp/opt && swiftc -O window-bounds-of-pid.swift -o window-bounds-of-pid && swiftc -O display-mode-flip.swift -o display-mode-flip && bash hidden-card-check.sh ./openproof'
```

Pass: `CYCLES: 200 of 200`, `DISPLAY CHANGE: 5 of 5`, `REPAINT: 20 of 20`.
