# OpenProof

An open-source Grammarly for every app. OpenProof checks each sentence as you finish it with a hosted language model (Google's `gemini-flash-latest` by default, or any OpenAI-compatible endpoint). It flags spelling and grammar mistakes only, never wording or style: mistakes are underlined in place; right-click one to see the fix and accept or ignore it, as in Grammarly. A sentence that makes no sense as written gets an optional corrected version. Press **Ctrl+Alt+Q** (on a Mac, **Ctrl+Option+Z**) for the full list, then **Enter** to accept every fix. Each sentence it checks is sent to the model's endpoint.

It is built to sit next to [OpenWhisper](https://github.com/JamesHuckle/OpenWhisper): dictate with one, polish with the other. See [docs/openwhisper.md](docs/openwhisper.md).

## How it works

```
 focus a text box ──► checked at once (whatever is already in it), then again whenever
 or edit it            its text changes and settles: 0.9 s for finished sentences, 2.5 s
                       for the one you're still typing. Every new sentence goes to the model
                       at once, in the background, so underlines
                       fill in as answers arrive and a click never waits for the model. A
                       finished sentence is sent while you are still typing the next one, and
                       its underlines appear as you go.
                       Apps that hide their text: a keyboard hook notices "." "!" "?" or Enter
                        │
                        ▼
 read the field: 1. UI Automation (most apps; skips password fields)
                 2. Chromium/Electron apps (T3 Code, Slack, Teams, Discord): switch on their
                    accessibility tree the way a screen reader does, then 1.
                 3. anything else: what you typed since the caret last moved (kept in memory only)
                        │
                        ▼
 openproof-core: the model (Gemini Flash) checks each finished sentence, ~2 s each,
                 cached per sentence; guards reject answers, rewrites and edits to names,
                 numbers, URLs and code
                        │
                        ▼
 badge on the field: grey = checking · green = clean · red n = n suggestions
                        │  Ctrl+Alt+Q or click
                        ▼
 review panel (separate short-lived process): Accept · Ignore · Add word · Accept all · Rewrite
                        │
                        ▼
 fixes go back sentence by sentence (select + paste via UI Automation, so formatting
 elsewhere is untouched); falls back to setting the value; for typed text, selects it
 back with Shift+Left, confirms the selection matches, then pastes; your clipboard is
 restored afterwards
```

- **Every sentence is checked, but nothing interrupts you.** Click into a draft and it is checked straight away; edit it anywhere and it is checked again once you pause. There are no pop-ups while you type, just the count on the badge inside the box. Click the count for every suggestion found so far.
- **Manual trigger.** Ctrl+Alt+Q checks the focused field, or just the selection if you have one. In apps that UI Automation can't read, it falls back to copying the selection or the whole field, then restores your clipboard. The tray menu has "Check now" too.
- **Dictionary and ignore.** "Add word" means a word is never flagged or changed again. "Ignore" hides that suggestion in that sentence for good. Both are plain text files you can edit.
- **Mistakes only.** OpenProof fixes spelling, grammar, punctuation and capitalisation and leaves your wording alone: it never suggests clearer, shorter or more formal phrasing. It never adds or removes quotation marks either: sentences are checked one at a time, so a quotation that runs over several sentences would otherwise look unclosed. Only a sentence that falls apart (jumbled, or so many mistakes a reader couldn't tell what it means) gets a corrected version on offer.
- **Formatting stays yours.** Bullets, numbering, checkboxes, headings, quotes and Markdown/Slack formatting are not grammar errors. List fragments can stay lowercase and unpunctuated. OpenProof checks the words inside formatting while preserving the markers, links, code and layout.
- **Chunk-level highlighting.** Off by default; tick it in the tray. Instead of a mark per word, each passage of about 100 words with mistakes gets one mark; right-click it to see the passage as a diff (struck-through red, fixes in green) and accept it in one go.
- **Proofread tab.** The review panel (badge or Ctrl+Alt+Q) opens on the Proofread tab by default in every highlighting mode: the whole text as diffs, passage by passage. Click any change to keep your own wording there, or keep a passage as it was. Passages are only reworded if you type how you want them changed ("friendlier", "keep my sign-off") and press Redo. The Suggestions tab still lists every single fix.
- **Style memory.** Tick "Remember this for next time" and the instruction is saved to `style-notes.txt` and followed in every later instructed proofread and rewrite. When you keep your own wording, "Remember" makes OpenProof never suggest that change again (`rejected.txt`). Both are plain text files (tray: Style memory…).
- **Per-app styles.** Each app can have its own writing style. It shapes the corrections (Slack: lowercase starts are fine) and the **Rewrite** button (Outlook: professional and warm).
- **Works in every app.** Native Windows apps, Office, browsers and WebView apps expose their text through UI Automation. Chromium and Electron apps (T3 Code, Slack, Teams, Discord, Notion) hide it until a screen reader asks, so OpenProof asks (and asks again if Chrome switches it off). Anything that still hides its text (games, remote desktops, Java and some Qt apps) is checked from what you typed there, and fixes are pasted back only after OpenProof has selected the text and confirmed it matches. If it doesn't match, nothing changes. Ctrl+Alt+Q also works on any selection.
- **Any OpenAI-compatible model.** Gemini by default; point `endpoint` at OpenAI, OpenRouter, Ollama, LM Studio or a home server instead. If the model can't be reached (offline, or a bad key), the badge shows `!` (point at it to read the model's message) and nothing is changed.

## Install (Windows)

```powershell
cargo build --release                       # needs Rust; rust-toolchain.toml pins 1.99.1
setx GEMINI_API_KEY <your key>              # from Google AI Studio
.\target\release\openproof.exe              # starts the tray app
```

Tray menu: Check now · Check as I type · Chunk-level highlighting · Show fixes on hover · Start with Windows · Settings and app styles… · Dictionary… · Style memory… · Quit.

## Install (macOS)

For Macs with Apple silicon (M1 or later) and macOS 13 or newer. In Terminal:

```bash
curl -fsSL https://raw.githubusercontent.com/JamesHuckle/OpenProof/main/scripts/install-macos.sh | bash
```

It puts OpenProof in Applications and opens it, with no password and no "Open Anyway" step. Or download **OpenProof-macOS.dmg** from the [latest release](https://github.com/JamesHuckle/OpenProof/releases/latest), open it and drag OpenProof onto Applications.

The first time:

1. **Open Anyway** (only for the dmg). OpenProof is signed but not notarised by Apple, so the first open says Apple could not verify it. Click **Done**, open **System Settings > Privacy & Security**, scroll down to "OpenProof was blocked to protect your Mac", click **Open Anyway** and confirm with your password or Touch ID.
2. **Accessibility.** OpenProof reads and fixes the text box you are typing in through Accessibility. Switch it on in **System Settings > Privacy & Security > Accessibility** (macOS offers to take you there on first start). No restart is needed.
3. **Your Gemini API key.** Get a free key at [Google AI Studio](https://aistudio.google.com/apikey). Click OpenProof's icon in the menu bar, choose **Set Gemini API key…**, paste the key after `GEMINI_API_KEY=` and save. It works at once. The key stays in `~/.local/share/openproof/secrets.env`, readable only by you, and goes only to the model's endpoint. Until there is a key, OpenProof says so, and the badge shows `!`.

Then type anywhere: it checks as you go, and **Ctrl+Option+Z** (Control, Option and Z; Option is the key marked ⌥ or alt) opens the review for the text box you are in. Menu-bar icon: Check now · Check as I type · Start at login · Settings and app styles… · Dictionary… · Set Gemini API key… · Open log · Quit.

The command line is inside the app: `/Applications/OpenProof.app/Contents/MacOS/openproof check "i has a apple"`.

## Settings

`%LOCALAPPDATA%\OpenProof\config.toml` is created on first run. The app reloads it automatically when you save.

```toml
dialect = "british"            # american, canadian, australian, indian
auto_check = true
hotkey = "Ctrl+Alt+Q"
default_style = "Polite, direct and easy to understand. Keep my voice."
clarity = true                 # offer a corrected version when a sentence makes no sense as written
highlighting = "word"          # a mark per mistake; "chunk": one mark per passage, shown as a diff and accepted whole (tray: Chunk-level highlighting)
show_fixes = "right_click"     # right-click an underline for its card; "hover": rest the mouse on it (tray: Show fixes on hover)
chunk_words = 100              # words per passage in chunk mode and on the Proofread tab

[llm]
mode = "remote"                # "off" turns checking off
endpoint = "https://generativelanguage.googleapis.com/v1beta/openai"
remote_model = "gemini-flash-latest"  # Google's alias for the newest Flash (Gemini 3.8 Flash in October 2026)
api_key_env = "GEMINI_API_KEY"   # environment variable holding the key
reasoning_effort = "low"         # dropped automatically if a newer model rejects it

[[app]]
process = "slack"
style = "Casual team chat. Short and friendly; lowercase starts and missing full stops are fine."

[[app]]
process = "chrome"
title_contains = "Gmail"
style = "Professional email. Clear, warm and concise."

[[app]]
process = "windowsterminal"
disabled = true                # terminals, code editors and password managers are off by default
```

## Using it

1. Start `openproof.exe`. A blue tick appears in the tray.
2. Type anywhere. When you finish a sentence (`.` `!` `?` or Enter) and pause for about a second, OpenProof checks it:
   - **Wavy underlines** appear under mistakes: red for spelling, blue for grammar, orange for capitalisation, purple for punctuation.
   - A **thin straight teal line** under a whole sentence means it makes no sense as written, and a corrected version is on offer.
   - A small **badge** at the bottom-right of the field shows the count: grey `…` checking, green `✓` no problems (fades), red number = suggestions, orange `!` something failed (the model couldn't run, or an Accept or Apply could not change the text). A short message beside the badge says why in plain words, and comes back when you point at the `!`. If OpenProof freezes and restarts in the middle of something you clicked, the next start says so. The tick only appears once everything is checked, including the sentence you are still typing (checked after a 2.5 s pause).
3. **Right-click** an underline and a card appears below it, like Grammarly's. The click goes to OpenProof only, so the app's own menu (Chrome's, Word's) doesn't open over it; anywhere else right-click works as usual. Prefer hovering? Tick "Show fixes on hover" in the tray (cards then never pop up while you type, only once the mouse rests on a mark):
   - a single word shows ~~recieved~~ → **received**; a restructured phrase shows the sentence with the change marked; a "hard to follow" card shows the whole corrected sentence;
   - **Accept** fixes just that, in place, and leaves your cursor where it was; **Ignore** hides it for good; **Add to dictionary** (spelling) means the word is never flagged again.
   - **Ignore all** hides every suggestion in that text box at once, for when you're in a rush.
   The card never takes focus and closes as soon as you type.
4. Press **Ctrl+Alt+Q**, or click the badge, for the full list. **Enter** (or "Accept all") applies every word-level fix; sentence rewrites are only applied when you accept them one by one. **Delete** (or "Ignore all") ignores everything left. **Esc** closes the list without changes. **Rewrite…** rewrites the whole text in the app's style.
5. **Right-click the badge** to rephrase the whole message: the list opens on its Proofread tab with every passage reworded (shown as a diff; click a change to keep your own words). Type a different instruction and press Redo to try again, **Enter** applies it, **Esc** leaves your text as it was. **Ignore all** there (or **Delete**) keeps your text as it is and hides every suggestion in it for good, including any the model was still working on.

Underlines follow your edits: delete or retype a flagged word and its underline goes straight away, without waiting for the next check.

Fixes go straight back into the field and your clipboard is put back as it was. Select some text first and Ctrl+Alt+Q checks only the selection. The tray menu has Check now, Check as I type (on/off), Start with Windows, Settings and app styles, and Dictionary.

Each mistake is found in the field once per check. While you scroll, the underlines move with the text about 30 times a second, without checking or searching again.

Underlines need the app to say where its text is on screen. That covers native Windows apps, Office, browsers and Electron apps such as T3 Code and Slack. In apps that hide their text entirely you still get the badge and Ctrl+Alt+Q.

## Choosing the model (October 2026)

`bench/` holds sentence sets with real mistakes (typos, homophones, agreement, tense, British spellings, unpunctuated dictation, a verb that lost its "s" after a dropped subject such as "Sound like a plan") and correct sentences that must stay untouched (names, jargon, casual chat, times like 7pm). `messages.jsonl`, `hard.jsonl`, `casual.jsonl` and `wordy.jsonl` come from real replies and past misses. Run through the real engine (sentence by sentence, with the guards), across hard, casual, messages, cases, fresh and holdout (172 mistakes, 122 correct sentences; hard and casual three times each):

| Model | Fixed | Correct ones changed | Per sentence (typical / slowest) |
|---|---|---|---|
| **`gemini-flash-latest` (= Gemini 3.8 Flash), `"low"`** | **172** | 4 (all "heads-up") | 2 s / 3-4.7 s |
| Gemini 3.8 Flash, `"medium"` | 172 | 0 | 3.4 s / 6-9 s |
| Gemini 3.5 Flash, `"minimal"` | 171 | 7 | 1 s / 2 s |
| Claude Haiku 5.5, `"low"` (OpenRouter) | 166 | 0 | 0.9 s / 1.7 s |

OpenProof uses `gemini-flash-latest` at `"low"`, so it moves to each new Flash without a config change; if a new model rejects the thinking level, it is dropped. Re-run the bench when Google moves the alias: `openproof bench --cases bench/messages.jsonl` (add `--models a,b`, `--reasoning`, `--endpoint` and `--key-env` to compare others). Results are in `bench/results/`.

DeepSeek V4.1 Flash via OpenRouter (`reasoning_effort = "none"`) was as accurate on the other sets, faster and about a tenth of the price, but missed "Sound like a plan" in every run. To use it: `endpoint = "https://openrouter.ai/api/v1"`, `remote_model = "deepseek/deepseek-v4.1-flash-1017"`, `api_key_env = "OPENROUTER_API_KEY"`, `reasoning_effort = "none"`. Thinking at default levels adds 2-4 s per sentence and gains nothing here. Gemini has no greedy decoding, so repeated runs differ slightly.

Earlier versions ran a small local model (Gemma 4 E2B through llama.cpp) on the laptop. It missed everyday mistakes such as "Look like you are booked in for Wednesday", so OpenProof moved to Gemini, and the local model was removed to keep the app small. The idle app holds about 15 MB of RAM.

## Command line and API

```
openproof check "i has a apple"            # suggestions + corrected text
openproof check --app slack --json -       # stdin, JSON out
openproof rewrite --style "formal" "hey can u send it"
openproof proofread --app outlook --instruction "keep it short" -   # passages; reworded as a whole only with an instruction
openproof add-word Zoon
openproof serve                            # API only (Linux, servers, OpenWhisper sidecar)
openproof bench --models gemini-flash-latest,gemini-3.5-flash --cases bench/messages.jsonl
```

The desktop app and `serve` expose `POST /v1/check`, `/v1/rewrite`, `/v1/proofread` (passages; reworded only with an `instruction`), `/v1/words`, `/v1/ignore`, `/v1/notes`, `/v1/reject`, `GET /v1/status` and `GET /v1/underlines` on `127.0.0.1`. See [docs/openwhisper.md](docs/openwhisper.md).

## Platforms

| | Status |
|---|---|
| Windows 10/11 | Desktop app: tray, shortcut, badge, review, auto-apply. Tested end to end. |
| macOS 13+ (Apple silicon) | Menu-bar app: a download on [Releases](https://github.com/JamesHuckle/OpenProof/releases/latest) (see Install (macOS); `scripts/macos-app.sh` builds it from source). **Ctrl+Option+Z** opens the review (Q sits beside Cmd+Q). Checks as you type with the badge, the notice beside it, and the right-click card. Underlines need the app to say where its words are (`AXBoundsForRange`): TextEdit, other native Cocoa text boxes and plain web text areas in Chrome do; rich web editors (contenteditable, as in Gmail, Slack and other Electron apps) answer with empty rectangles, so there you get the badge, its count and the review, but no underlines. |
| Linux (Ubuntu) | `openproof-core`, CLI and API are portable Rust. `openproof` runs the API. The desktop integration (AT-SPI text access, hotkey, badge) is still to do and is **not yet compiled or tested on Linux**. |
| Android | Planned through OpenWhisper's accessibility service. See [docs/android.md](docs/android.md). |

## Development

```
crates/openproof-core   engine: sentences, LLM backends and guards, diff, dictionary, styles
crates/openproof        CLI, local API, review panel (egui), Windows app (win/), Mac app (mac/)
scripts/                Mac app bundle, release downloads (dmg, zip) and the one-line installer
bench/                  benchmark cases and results
tests/e2e-windows.ps1   end-to-end test against a throwaway window
tests/ui/               UI robustness test: right-clicks each underline, clicks Accept, times it
tests/demo-chrome.ps1   visible demo in a throwaway Chrome window, optionally recorded
```

- Unit tests: `cargo test`
- Releases: raise `version` in `Cargo.toml` and push to main. `.github/workflows/release.yml` tests, builds and signs the Mac app (`scripts/macos-release.sh`), checks that it starts, and publishes `vX.Y.Z` with `OpenProof-macOS.dmg` and `OpenProof-macOS.zip`. It runs only while the repository is public; run it again by hand with `gh workflow run release.yml`.
- End-to-end (sends real keystrokes to its own test window; waits until you're idle):
  `powershell -File tests\e2e-windows.ps1 [-Control TextBox|RichTextBox|Wpf] [-ForceTyped] [-Chunk] [-NoEarlyTick]`
  (`-Chunk -Control Wpf`: one passage mark and the Proofread tab; `-NoEarlyTick`: no tick until checking is over)
- UI robustness (real mouse and keyboard, so run it on a spare desktop such as a test VM, never your own):
  `powershell -File tests\ui\run.ps1 -Exe target\release\openproof.exe -Out <dir> -Target chrome-textarea|chrome-editable|chrome-gmail|chrome-gmail-pasted|chrome-long|wpf -Scenario accept-each|accept-while-busy|type-then-accept|chunk-accept|duplicates|accept-all|typing|email|ignore-all|rephrase|proofread-ignore-all|badge-drag|long [-DelayMs 1500] [-Model fake|gemini]`.
  The exit code is 0 only on PASS. Add `+flaky` to any target (such as `wpf+flaky`) to make OpenProof see the field the way Chrome has at its worst. `chrome-long` always runs `long`, and `long` needs `chrome-long`.
  By default a scripted stand-in model (`tests\ui\fake-llm.ps1`) answers with a realistic delay; `-Model gemini` uses the real one, with the key in `$env:OPENPROOF_TEST_KEY`. `accept-all` accepts whatever the model suggests in an email; `typing` types it at a person's pace and times each sentence's underlines. Each run writes `result.json` (time to underlines, click-to-change for every Accept, any flicker), screenshots, OpenProof's log and `model-calls.jsonl`.
  How it reports its outcome is tested without a desktop, on any system with PowerShell 7: `pwsh -NoProfile -File tests/ui/run.tests.ps1`.
- Model call timings: set `OPENPROOF_TRACE_FILE=calls.jsonl` and OpenProof appends one line per call to a hosted model (start, duration, prompt, sentence length; never the text).
- Snapshot of the review panel without showing it: set `OPENPROOF_REVIEW_SNAPSHOT=out.png` and run `openproof review in.json out.json`.
- Closing the Mac review panel or card from a shell while the menu-bar app keeps running (each is its own `openproof review <in> <out>` or `openproof card` process): `for p in $(pgrep -x openproof); do ps -o args= -p $p | grep -Eq ' review [^ ]+ [^ ]+\.json$' && kill $p; done`, with `' card$'` in place of the pattern for the card. The patterns match the end of the command line, so a folder named `review` or `card` in the app's path does not select the menu-bar app. Agents' Bash guard refuses `pkill -f` and `pgrep -f`; they would also match the menu-bar app.

Licence: Apache-2.0. The word list in `crates/openproof-core/data` is from SCOWL/ESDB by Kevin Atkinson; see `WORDS-LICENSE.txt`.
