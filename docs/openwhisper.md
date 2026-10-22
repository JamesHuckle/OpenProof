# Attaching OpenProof to OpenWhisper

OpenWhisper and OpenProof stay separate apps that talk over a local API. Either one works on its own.

## Today (no OpenWhisper changes needed)

Run both apps. OpenProof checks anything typed in any app. When OpenWhisper pastes a dictation into a field, OpenProof sees the new sentences on the next pause like any other text. Dictation is already well punctuated, though, so typed text is where it helps most.

## Local API

The desktop app (and `openproof serve` on Linux) listens on `127.0.0.1`. It uses port 38111, or the next free port, and writes the actual port to `%LOCALAPPDATA%\OpenProof\api-port.txt` (`~/.local/share/openproof/api-port.txt` on Linux). It refuses requests that carry a browser `Origin` header, so web pages can't call it.

```http
POST /v1/check
{"text": "...", "app": "slack", "title": "", "use_model": true, "only_complete": false}
-> {"text", "corrected", "suggestions": [{"id","start","end","start_utf16","end_utf16",
     "original","replacements","message","category","source","tentative"}], "model", "model_error", "millis"}

POST /v1/rewrite   same body, optional "style"   -> {"rewritten", "style", "millis"}
POST /v1/words     {"word": "Zoon"}               adds to the shared dictionary
POST /v1/ignore    {"id": "<suggestion id>"}      hides that suggestion from now on
GET  /v1/status    last badge state (diagnostics)
GET  /health
```

`start_utf16`/`end_utf16` are ready to use for JavaScript (the Tauri UI) and Kotlin strings.

## Integration steps in OpenWhisper (proposed, not done)

1. **Offline refine.** OpenWhisper's worker currently "refines" each transcript with an OpenAI chat call (`openai_client.polish`). Add a "Local (OpenProof)" refine option: POST the transcript to `/v1/check` and paste `corrected`, or to `/v1/rewrite` with the app's style for a fuller rewrite. Refine then works offline, at no cost, and with the same per-app styles.
2. **One tray, one model.** OpenWhisper can start `openproof.exe` as a Tauri sidecar (it already ships `binaries/`), so users install one thing. Both apps share one loaded model through the API.
3. **Android.** See [android.md](android.md). The accessibility service OpenWhisper already has is the right place to host the check-as-you-type pill.

Note: in OpenWhisper, every push to `main` is a full signed production release. These steps should land deliberately, with their own testing.
