# Android plan

Nothing here is built yet. The desktop app comes first; this is how the same engine reaches Android.

## The engine on the phone

`openproof-core` is plain Rust with no Windows dependencies, so it builds for Android unchanged:

- **Engine.** Build it with `cargo ndk -t arm64-v8a build --release` and call it from Kotlin through a small JNI shim (`check(text, app) -> json`). It is tiny (a few MB) and keeps the same prompt, guards and per-sentence cache as the desktop.
- **Model.** The same hosted model as the desktop (`gemini-flash-latest` through Gemini's OpenAI-compatible endpoint), so the phone needs no model download and gets the desktop's accuracy. The API key comes from OpenWhisper's settings.

## Getting at the text

There are two complementary routes. Neither replaces the user's keyboard (Samsung Keyboard stays).

1. **OpenWhisper's accessibility service, primary.** `OpenWhisperAccessibilityService`, `FocusedEditorSearch` and `AccessibilityEditorAdapter` already find the focused editor and write into it, including OneNote and other embedded editors. Add a listener for `TYPE_VIEW_TEXT_CHANGED`. When the text ends a sentence (`.`, `!`, `?` or a new line) and typing has paused for about 900 ms, run the same `check(only_complete = true)` the desktop uses. Show the result as a count on OpenWhisper's existing pill beside the keyboard (`DictationOverlayWindow`). Tapping the pill opens a bottom sheet: the same cards as the desktop review panel, with Accept, Ignore, Add word, Accept all and Rewrite. Apply fixes with `ACTION_SET_TEXT`, or with `ACTION_SET_SELECTION` plus paste for editors that reject `SET_TEXT`. This is the same apply-by-sentence approach as the desktop.
2. **`SpellCheckerService`, optional.** Android lets an app register as the system spell checker (Settings → Language & input → Spell checker). Apps that use standard `EditText` then underline the words it flags, inline. That gives inline underlines in apps that honour it. Samsung often hides the setting, and many apps ignore it, so it supplements route 1 rather than replacing it.

## Per-app styles

The accessibility event carries the package name (`com.Slack`, `com.whatsapp`, `com.google.android.gm`). Map these onto the same `[[app]]` profiles as the desktop. A shared `config.toml` synced through OpenWhisper's settings would keep the phone and the PC consistent.

## Order of work

1. JNI build of `openproof-core`, behind a setting in OpenWhisper Android, with the Gemini key in its settings.
2. Bottom-sheet review UI and the pill count.
3. Optional `SpellCheckerService`.
