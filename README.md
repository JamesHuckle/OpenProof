# OpenProof

An open-source, local-first Grammarly for every app. OpenProof checks each sentence as you finish it with a small language model (Gemma 4 E2B) that runs on your own machine. Mistakes are underlined in place; hover one to see the fix and accept or ignore it, as in Grammarly. Garbled sentences get an optional clearer rewrite. Press **Ctrl+Alt+Q** for the full list, then **Enter** to accept every fix. Nothing you type leaves your computer.

It is built to sit next to [OpenWhisper](https://github.com/JamesHuckle/OpenWhisper): dictate with one, polish with the other. See [docs/openwhisper.md](docs/openwhisper.md).

## How it works

```
 focus a text box ──► checked at once (whatever is already in it), then again whenever
 or edit it            its text changes and settles: 0.9 s for finished sentences, 2.5 s
                       for the one you're still typing. One sentence at a time, so the count
                       and underlines fill in as it goes and a click never waits for it.
                       Apps that hide their text: a keyboard hook notices "." "!" "?" or Enter
                        │
                        ▼
 read the field: 1. UI Automation (most apps; skips password fields)
                 2. Chromium/Electron apps (T3 Code, Slack, Teams, Discord): switch on their
                    accessibility tree the way a screen reader does, then 1.
                 3. anything else: what you typed since the caret last moved (kept in memory only)
                        │
                        ▼
 openproof-core: small LLM (llama.cpp) checks each finished sentence, ~1 s on a laptop CPU,
                 cached per sentence; guards reject answers, rewrites and edits to names,
                 numbers, URLs and code; loaded on demand, unloaded after 10 min idle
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
- **Per-app styles.** Each app can have its own writing style. It shapes the corrections (Slack: lowercase starts are fine) and the **Rewrite** button (Outlook: professional and warm).
- **Works in every app.** Native Windows apps, Office, browsers and WebView apps expose their text through UI Automation. Chromium and Electron apps (T3 Code, Slack, Teams, Discord, Notion) hide it until a screen reader asks, so OpenProof asks (and asks again if Chrome switches it off). Anything that still hides its text (games, remote desktops, Java and some Qt apps) is checked from what you typed there, and fixes are pasted back only after OpenProof has selected the text and confirmed it matches. If it doesn't match, nothing changes. Ctrl+Alt+Q also works on any selection.
- **Model fallbacks.** If the model can't load, the badge shows `!`. You can point OpenProof at any OpenAI-compatible server instead (Ollama, LM Studio, a home server or OpenAI) with `mode = "remote"`.

## Install (Windows)

```powershell
cargo build --release                       # needs Rust; rust-toolchain.toml pins 1.99.1
.\target\release\openproof.exe setup        # downloads llama.cpp (CPU) and Gemma 4 E2B (3.1 GB)
.\target\release\openproof.exe              # starts the tray app
```

Tray menu: Check now · Check as I type · Start with Windows · Settings and app styles… · Dictionary… · Quit.

Other models: `openproof setup --list`, then for example `openproof setup --model qwen3.5-2b` (smaller download, 1.2 GB). Add `--gpu` to also install the Vulkan build.

## Settings

`%LOCALAPPDATA%\OpenProof\config.toml` is created on first run. The app reloads it automatically when you save.

```toml
dialect = "british"            # american, canadian, australian, indian
auto_check = true
hotkey = "Ctrl+Alt+Q"
default_style = "Polite, direct and easy to understand. Keep my voice."
clarity = true                 # offer a rewrite when a whole sentence is hard to follow

[llm]
mode = "local"                 # local | remote
model = "gemma-4-E2B-it-Q4_K_M.gguf"
gpu = false                    # Vulkan: ~25% faster on an iGPU but ~5x the private RAM
idle_unload_secs = 600         # free the model's RAM after 10 minutes without a check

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

1. Start `openproof.exe`. A blue tick appears in the tray. The model loads the first time you type (a few seconds) and unloads after 10 idle minutes.
2. Type anywhere. When you finish a sentence (`.` `!` `?` or Enter) and pause for about a second, OpenProof checks it:
   - **Wavy underlines** appear under mistakes: red for spelling, blue for grammar, orange for capitalisation, purple for punctuation.
   - A **thin straight teal line** under a whole sentence means it reads as garbled or confusing, and a clearer rewrite is on offer.
   - A small **badge** at the bottom-right of the field shows the count: grey `…` checking, green `✓` no problems (fades), red number = suggestions, orange `!` the model couldn't run.
3. **Hover** an underline for a moment and a card appears below it, like Grammarly's:
   - a single word shows ~~recieved~~ → **received**; a restructured phrase shows the sentence with the change marked; a clarity card shows the whole rewritten sentence;
   - **Accept** fixes just that, in place, and leaves your cursor where it was; **Ignore** hides it for good; **Add to dictionary** (spelling) means the word is never flagged again.
   The card never takes focus, so you can carry on typing.
4. Press **Ctrl+Alt+Q**, or click the badge, for the full list. **Enter** (or "Accept all") applies every word-level fix; sentence rewrites are only applied when you accept them one by one. **Esc** closes the list without changes. **Rewrite…** rewrites the whole text in the app's style.

Fixes go straight back into the field and your clipboard is put back as it was. Select some text first and Ctrl+Alt+Q checks only the selection. The tray menu has Check now, Check as I type (on/off), Start with Windows, Settings and app styles, and Dictionary.

Underlines need the app to say where its text is on screen. That covers native Windows apps, Office, browsers and Electron apps such as T3 Code and Slack. In apps that hide their text entirely you still get the badge and Ctrl+Alt+Q.

## Choosing the model (October 2026)

We benchmarked current small open models on 182 everyday sentences: 117 with real mistakes (typos, homophones, agreement, tense, British spellings, unpunctuated dictation) and 65 correct ones that must stay untouched (names, jargon, chat, times like 7pm, questions and instruction-like text). There are three sets: `bench/cases.jsonl` (50), `bench/holdout.jsonl` (82) and `bench/fresh.jsonl` (50), which was written after the prompt was last changed. All runs use greedy decoding, Q4_K_M, llama.cpp b11815, on the CPU of an Intel Core Ultra 7 258V laptop.

| Model (Q4_K_M) | Download | Fixed | False alarms | Laptop CPU per sentence | Private RAM while loaded | Galaxy S26 Ultra per sentence (projected) |
|---|---|---|---|---|---|---|
| **Gemma 4 E2B** (default) | 3.1 GB | **113/117 (97%)** | **0/65** | 1.1 s | **285 MB** | 0.3-0.4 s (1 s for a 20-word sentence) |
| Gemma 4 E4B | 5.0 GB | 115/117 (98%) | 2/65 | 2.1 s | 365 MB | 0.6-0.8 s (2 s) |
| Qwen3.5-4B | 2.7 GB | 103/117 (88%) | 0/65 | 2.4 s | 675 MB | 0.5-0.7 s (1.6 s) |
| Qwen3.5-2B | 1.2 GB | 94/117 (80%) | 3/65 | 1.0 s | 430 MB | 0.3-0.4 s (0.9 s) |
| Qwen3.5-0.8B | 0.5 GB | ~50% (first prompt) | 0 | 0.4 s | 425 MB | 0.1-0.2 s |
| LFM2.5-2.6B, LFM2.5-8B-A1B | 1.7 / 5.2 GB | ~0% | 0 | 5-7 s | 170 MB | not suitable: they reason at length and the guards reject the output |

Gemma 4 E2B computes like a 2B model, but most of its file is per-layer embedding tables that are only looked up, so it runs at 2B speed with near-4B accuracy. Its false alarms on the first prompt were matters of taste ("standup" to "stand-up", "7pm" to "7 pm"), which the current prompt and protected spans prevent.

**Clarity rewrites.** `bench/clarity.jsonl` has 18 garbled sentences and 10 clear ones. With the current prompt, Gemma 4 E2B offers a rewrite for 12 of the 18 garbled sentences ("Is it possible for you to me call back when free you are?" becomes "Could you call me back when you are free?"). It offers one for only 1 of the other 192 sentences, because the clarity question is only asked when a sentence has two or more mistakes or the fixer wanted to change it heavily. Word-level results with clarity on: 113/117 fixed, 0/75 false alarms, about 1.3-1.5 s per sentence on the laptop CPU. A few rewrites change the meaning, which is why they are only ever offered, never applied with Accept all. Results are in `bench/results/v6-*`.

**Phone projection.** The S26 Ultra uses the Snapdragon 8 Elite Gen 5 for Galaxy. Qualcomm publishes llama.cpp (q4_0) speeds for these models on that chip (Qualcomm AI Hub cards on Hugging Face: `qualcomm/Gemma-4-E2B-it`, `qualcomm/Qwen3.5-2B` and others; Qwen3-4B stands in for Qwen3.5-4B). `bench/phone_projection.py` combines those with the tokens each sentence actually needed in our benchmark (about 24 new prompt tokens, because the instructions are cached, and 10-30 generated). The phone generates Gemma 4 E2B at about 32 tokens/s, faster than this laptop's CPU (about 18 tokens/s). These are projections, not measurements on the phone.

**On RAM.** Weights are memory-mapped from disk and llama.cpp's CPU weight repacking is off, so they count as reclaimable file cache (the working set) rather than private memory. What OpenProof itself holds is about 15 MB for the idle app (it was about 95 MB when it bundled Harper), plus about 285 MB for Gemma 4 E2B while you're writing. That part is freed after 10 idle minutes. For comparison, Grammarly's desktop app used about 1.5 GB on the same laptop.

Harper (a rule-based checker) was used alongside the model in the first version. With a 2B model it added one fix in 30 for about 90 MB of always-on memory and some noise; Gemma 4 E2B alone now fixes 97%, so it was removed.

## Command line and API

```
openproof check "i has a apple"            # suggestions + corrected text
openproof check --app slack --json -       # stdin, JSON out
openproof rewrite --style "formal" "hey can u send it"
openproof add-word Zoon
openproof serve                            # API only (Linux, servers, OpenWhisper sidecar)
openproof bench --cpu --models qwen3.5-2b,qwen3.5-0.8b
```

The desktop app and `serve` expose `POST /v1/check`, `/v1/rewrite`, `/v1/words`, `/v1/ignore` and `GET /v1/status` on `127.0.0.1`. See [docs/openwhisper.md](docs/openwhisper.md).

## Platforms

| | Status |
|---|---|
| Windows 10/11 | Desktop app: tray, shortcut, badge, review, auto-apply. Tested end to end. |
| Linux (Ubuntu) | `openproof-core`, CLI and API are portable Rust. `openproof` runs the API. The desktop integration (AT-SPI text access, hotkey, badge) is still to do and is **not yet compiled or tested on Linux**. |
| Android | Planned through OpenWhisper's accessibility service. See [docs/android.md](docs/android.md). |

## Development

```
crates/openproof-core   engine: sentences, LLM backends and guards, diff, dictionary, styles
crates/openproof        CLI, local API, review panel (egui), Windows app (win/)
bench/                  benchmark cases and results
tests/e2e-windows.ps1   end-to-end test against a throwaway window
tests/demo-chrome.ps1   visible demo in a throwaway Chrome window, optionally recorded
```

- Unit tests: `cargo test`
- End-to-end (sends real keystrokes to its own test window; waits until you're idle):
  `powershell -File tests\e2e-windows.ps1 [-Control TextBox|RichTextBox|Wpf] [-ForceTyped]`
- Snapshot of the review panel without showing it: set `OPENPROOF_REVIEW_SNAPSHOT=out.png` and run `openproof review in.json out.json`.

Licence: Apache-2.0. llama.cpp (MIT), Gemma 4 and Qwen3.5 (Apache-2.0) keep their own licences. The word list in `crates/openproof-core/data` is from SCOWL/ESDB by Kevin Atkinson; see `WORDS-LICENSE.txt`.
