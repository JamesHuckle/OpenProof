# Hidden card check (macOS VM)

Checks that a hidden suggestion card leaves nothing on screen. Before the fix, a hidden card was only moved to (-32000, -32000); the next display change (wake, a second screen) put it back where it was last shown, invisible but taking the mouse over every app.

Run in the macOS VM, never on a real desktop (it changes the display mode):

```
tart exec -i windock-test bash -c 'mkdir -p /tmp/opt && tar -x -C /tmp/opt' < <(tar -c -C tests/macos-vm . )
tart exec -i windock-test bash -c 'cat > /tmp/opt/openproof && chmod +x /tmp/opt/openproof' < target/release/openproof
tart exec windock-test bash -c 'cd /tmp/opt && swiftc -O window-bounds-of-pid.swift -o window-bounds-of-pid && swiftc -O display-mode-flip.swift -o display-mode-flip && bash hidden-card-check.sh ./openproof'
```

Pass: `CYCLES: 200 of 200`, `DISPLAY CHANGE: 5 of 5`, `REPAINT: 20 of 20`.

# Applying a review in a Gmail-shaped draft (macOS VM)

Chrome selects some offsets in rich editors a character or more away from where they are asked for, and takes an Accessibility text write without making it; OpenProof must check each selection before it pastes (2026-12-16, "Thanks a lot," became "TThanks so much,ames"). Needs Google Chrome in the VM.

```
tart exec -i windock-test bash -c 'cat > /tmp/gmail-draft.html' < tests/macos-vm/gmail-draft.html
tart exec windock-test bash -c 'open -na "Google Chrome" --args --no-first-run --no-default-browser-check --user-data-dir=/tmp/chrome-gmail file:///tmp/gmail-draft.html'
cargo test --release -p openproof --bin openproof --no-run   # note the test binary it names
tart exec -i windock-test bash -c 'cat > /tmp/openproof-tests && chmod +x /tmp/openproof-tests' < <test binary>
tart exec windock-test bash -c 'osascript -e "tell application \"Google Chrome\" to activate"; sleep 1; /tmp/openproof-tests --ignored --exact mac::app::tests::applies_a_review_in_a_gmail_shaped_draft_in_chrome'
```

Pass: `test result: ok. 1 passed`. Reload the page before running again.
