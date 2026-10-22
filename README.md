# OpenProof

An open-source, local-first Grammarly for every app. OpenProof checks each sentence as you finish it, using instant grammar rules plus a small language model that runs on your own machine. A small badge in the corner of the field shows how many suggestions it has. Press **Ctrl+Alt+G**, or click the badge, to review them, then press **Enter** to accept them all. Nothing you type leaves your computer.

It is built to sit next to [OpenWhisper](https://github.com/JamesHuckle/OpenWhisper): dictate with one, polish with the other. See [docs/openwhisper.md](docs/openwhisper.md).

## How it works

```
 typing in any app ──► keyboard hook notices "." "!" "?" or Enter, waits for a 0.9 s pause
                        │
                        ▼
 UI Automation reads the focused field (never the clipboard; skips password fields)
                        │
                        ▼
 openproof-core ─┬─ Harper rules ............ every sentence, ~40 ms, always loaded
                 └─ small LLM (llama.cpp) ... only finished sentences, ~0.7 s, cached per sentence,
                                              loaded on demand, unloaded after 10 min idle
                        │
                        ▼
 badge on the field: grey = checking · green = clean · red n = n suggestions
                        │  Ctrl+Alt+G or click
                        ▼
 review panel (separate short-lived process): Accept · Ignore · Add word · Accept all · Rewrite
                        │
                        ▼
 fixes go back sentence by sentence (select + paste via UI Automation, so formatting
 elsewhere is untouched); falls back to setting the value, then to the clipboard;
 your clipboard is restored afterwards
```

- **Every finished sentence is checked, but nothing interrupts you.** There are no pop-ups while you type, just the count on the badge. Write freely and review at the end, or whenever you like.
- **Manual trigger.** Ctrl+Alt+G checks the focused field, or just the selection if you have one. In apps that UI Automation can't read, it falls back to copying the selection or the whole field, then restores your clipboard. The tray menu has "Check now" too.
- **Dictionary and ignore.** "Add word" means a word is never flagged or changed again. "Ignore" hides that suggestion in that sentence for good. Both are plain text files you can edit.
- **Per-app styles.** Each app can have its own writing style. It shapes the corrections (Slack: lowercase starts are fine) and the **Rewrite** button (Outlook: professional and warm).
- **Model fallbacks.** If the model can't load, the rules still run and the badge shows `!`. You can point OpenProof at any OpenAI-compatible server instead (Ollama, LM Studio, a home server or OpenAI) with `mode = "remote"`, or turn the model off.

## Install (Windows)

```powershell
cargo build --release                       # needs Rust; rust-toolchain.toml pins 1.99.1
.\target\release\openproof.exe setup        # downloads llama.cpp (CPU) and Qwen3.5-2B (1.2 GB)
.\target\release\openproof.exe              # starts the tray app
```

Tray menu: Check now · Check as I type · Start with Windows · Settings and app styles… · Dictionary… · Quit.

Other models: `openproof setup --list`, then `openproof setup --model qwen3.5-0.8b` (lite, 508 MB). Add `--gpu` to also install the Vulkan build.

## Settings

`%LOCALAPPDATA%\OpenProof\config.toml` is created on first run. The app reloads it automatically when you save.

```toml
dialect = "british"            # american, canadian, australian, indian
auto_check = true
hotkey = "Ctrl+Alt+G"
default_style = "Keep my voice. Fix mistakes only."

[llm]
mode = "local"                 # local | remote | off
model = "Qwen3.5-2B-Q4_K_M.gguf"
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

## Choosing the model (October 2026)

We benchmarked the current small open models on 50 everyday sentences (`bench/cases.jsonl`). There are 30 with real mistakes (typos, homophones, agreement, tense, British spellings) and 20 correct ones that must stay untouched, including names, jargon, questions and an instruction-like sentence. All runs are greedy decoding on an Intel Core Ultra 7 258V, CPU, llama.cpp b11815, Q4_K_M.

| Model (Q4_K_M) | Size | Fixed (model / +rules) | False alarms | Speed per sentence | Private RAM while loaded |
|---|---|---|---|---|---|
| **Qwen3.5-2B** (default) | 1.2 GB | **87% / 90%** | **0 / 20** | 0.73 s | 429 MB |
| Qwen3.5-0.8B (lite) | 0.5 GB | 57% / 77% | 0 / 20 | 0.55 s | 425 MB |
| LFM2.5-1.2B-Instruct | 0.7 GB | 77% / 83% | 1 / 20 | 1.12 s | 100 MB |
| Gemma 3 1B | 0.8 GB | 60% / 67% | 3 / 20 | 1.64 s | 160 MB |
| LFM2.5-350M | 0.2 GB | 43% / 57% (GPU run) | 3 / 20 | 0.18 s (GPU) | 0.5 GB (GPU) |
| Harper rules alone | — | 67% | 2 / 20 | 0.04 s | ~90 MB (always) |

Gemma 4 E2B was ruled out on size: its smallest sensible quant is about 3.1 GB. Full results are in `bench/results/`. Rerun them with `openproof bench`.

**On RAM.** The model's weights are memory-mapped from disk and llama.cpp's CPU weight repacking is disabled, so they show up as reclaimable file cache (the ~1.4 GB "working set") rather than private memory. Windows can drop and reload those pages. What OpenProof truly holds is about 95 MB for the app and rules, plus about 430 MB for the model, and the model part is only held while you're writing. It is freed after 10 idle minutes. For comparison, Grammarly's desktop app used about 1.5 GB on the same laptop.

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
crates/openproof-core   engine: sentences, Harper rules, LLM backends, diff, dictionary, styles
crates/openproof        CLI, local API, review panel (egui), Windows app (win/)
bench/                  benchmark cases and results
tests/e2e-windows.ps1   end-to-end test against a throwaway window
```

- Unit tests: `cargo test`
- End-to-end (sends real keystrokes to its own test window; waits until you're idle):
  `powershell -File tests\e2e-windows.ps1 [-Control TextBox|RichTextBox|Wpf]`
- Snapshot of the review panel without showing it: set `OPENPROOF_REVIEW_SNAPSHOT=out.png` and run `openproof review in.json out.json`.

Licence: Apache-2.0. Harper (Apache-2.0), llama.cpp (MIT), Qwen3.5 (Apache-2.0) and LFM2.5 (LFM Open License) keep their own licences.
