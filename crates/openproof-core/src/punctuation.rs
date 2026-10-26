//! Sentence-ending punctuation is a choice, not a chat-style error.

fn ending(text: &str) -> (usize, usize) {
    let end = text.trim_end().trim_end_matches(['"', '\'', '”', '’', ')', ']', '*', '_', '~']).len();
    let start = text[..end].trim_end_matches(['.', '!', '?', '…']).len();
    (start, end)
}

/// Restore the author's terminal marks while retaining genuine word fixes.
/// In WhatsApp, adding a final period is also a style edit. Internal sentence
/// boundaries and new question marks are still eligible for correction.
pub fn correction(original: &str, corrected: &str, optional_full_stop: bool) -> String {
    let (old_start, old_end) = ending(original);
    let (new_start, new_end) = ending(corrected);
    let old = &original[old_start..old_end];
    let new = &corrected[new_start..new_end];
    if !old.is_empty() || (optional_full_stop && new == ".") {
        format!("{}{}{}", &corrected[..new_start], old, &corrected[new_end..])
    } else {
        corrected.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CheckRequest, Engine, config::{Config, Paths}, llm::Llm};
    use std::sync::Arc;

    struct ContraryModel;
    impl Llm for ContraryModel {
        fn complete(&self, system: &str, user: &str, _: u32) -> Result<String, String> {
            if system.starts_with("You check whether") { return Ok("OK".into()); }
            let fixed = user.replace("teh", "the").replace("recieved", "received");
            let (start, end) = ending(&fixed);
            let mark = if start == end { "." } else { "" };
            Ok(format!("{}{}{}", &fixed[..start], mark, &fixed[end..]))
        }
        fn describe(&self) -> String { "contrary punctuation model".into() }
    }

    fn engine() -> Engine {
        Engine::with_llm(Config::default(), Paths { root: std::env::temp_dir().join(format!("openproof-punctuation-{}", std::process::id())) }, Some(Arc::new(ContraryModel)))
    }

    #[test]
    fn punctuation_check_accept_recheck_matrix() {
        let messages = [
            "I saw teh cat", "I saw teh cat.", "I saw teh cat!", "I saw teh cat?",
            "I saw teh cat...", "I saw teh cat…", "I saw teh cat?!",
            "\"I saw teh cat.\"", "“I saw teh cat.”", "(I saw teh cat.)",
            "I recieved teh report.", "I recieved teh report",
            "I saw teh cat. We recieved teh report.", "I saw teh cat\nWe recieved teh report",
            "I saw teh cat.\r\nWe recieved teh report", "• I saw teh cat", "**I saw teh cat.**",
            "I saw teh café 😀.", "I saw teh café 😀", "I saw teh cat.  ",
        ];
        for (app, title) in [("whatsapp.root", "WhatsApp"), ("WhatsApp.exe", ""), ("chrome", "(2) WhatsApp"), ("msedge.exe", "WhatsApp")] {
            for message in messages {
                for budget in [None, Some(1)] {
                    let e = engine();
                    let mut req = CheckRequest { app: app.into(), title: title.into(), model_budget: budget, ..CheckRequest::new(message) };
                    // Exercise incremental checks and accepting one card at a time.
                    for _ in 0..8 {
                        let result = e.check(&req);
                        assert!(result.model_error.is_none());
                        if let Some(s) = result.suggestions.first() {
                            req.text = e.accept(&req, &result, std::slice::from_ref(s));
                        }
                    }
                    let expected = message.replace("teh", "the").replace("recieved", "received");
                    assert_eq!(req.text, expected, "{app}: {message:?}, budget={budget:?}");
                    // A restart/cache eviction must not resurrect an opposite suggestion.
                    req.model_budget = None;
                    let fresh = engine();
                    assert!(fresh.check(&req).suggestions.is_empty(), "cold recheck: {req:?}");
                    assert!(fresh.proofread(&req, "").chunks.iter().all(|c| c.original == c.proposed));
                }
            }
        }
    }

    #[test]
    fn punctuation_policy_is_part_of_cache_identity() {
        let e = engine();
        let chat = CheckRequest { app: "whatsapp.root".into(), style: Some("Keep my voice".into()), ..CheckRequest::new("I saw the cat") };
        let formal = CheckRequest { app: "outlook".into(), ..chat.clone() };
        assert_eq!(e.check(&chat).corrected, chat.text);
        assert_eq!(e.check(&formal).corrected, "I saw the cat.");
        let e = engine();
        assert_eq!(e.check(&formal).corrected, "I saw the cat.");
        assert_eq!(e.check(&chat).corrected, chat.text);
        assert_eq!(e.check(&CheckRequest::new("I saw teh cat.")).corrected, "I saw the cat.");
    }

    #[test]
    fn punctuation_guard_preserves_boundaries_and_real_fixes() {
        for (before, model, expected) in [
            ("We recieved it.", "We received it", "We received it."),
            ("We recieved it", "We received it.", "We received it"),
            ("Are you comming", "Are you coming?", "Are you coming?"),
            ("We left it was late", "We left. It was late.", "We left. It was late"),
            ("We saw teh café.”", "We saw the café”", "We saw the café.”"),
            ("See you at 3.14.", "See you at 3.14", "See you at 3.14."),
        ] {
            assert_eq!(correction(before, model, true), expected);
        }
    }

    struct GarbledModel;
    impl Llm for GarbledModel {
        fn complete(&self, _: &str, _: &str, _: u32) -> Result<String, String> {
            Ok("I'm going to the shop later. Do you want me to buy anything".into())
        }
        fn describe(&self) -> String { "garbled".into() }
    }

    #[test]
    fn punctuation_clarity_suggestions_preserve_existing_full_stop() {
        let e = Engine::with_llm(Config::default(), Paths { root: std::env::temp_dir().join("openproof-punctuation-clarity") }, Some(Arc::new(GarbledModel)));
        let req = CheckRequest { app: "whatsapp.root".into(), ..CheckRequest::new("me going shop later maybe you want thing from it buy.") };
        let result = e.check(&req);
        let clarity = result.suggestions.iter().find(|s| s.category == crate::Category::Clarity).expect("a genuine clarity suggestion");
        assert!(clarity.replacements[0].ends_with('.'));
        assert!(e.proofread(&req, "").chunks[0].proposed.ends_with('.'));
    }

    #[test]
    #[ignore = "uses the configured hosted model and GEMINI_API_KEY"]
    fn punctuation_live_model_cold_rechecks() {
        let original = "Thanks for the update.\nThanks for the update\nI will see you tomorrow.\nI will see you tomorrow\nAre you coming tomorrow?\nThat sounds great!\nI have recieved the report.\nI have recieved the report\nWe can meet at 3pm.\nWe can meet at 3pm\nI will bring the coffee. See you there.\nI will bring the coffee. See you there";
        let expected = original.replace("recieved", "received");
        let mut text = original.to_string();
        for round in 0..3 {
            let engine = Engine::from_config(Config::default(), Paths { root: std::env::temp_dir().join(format!("openproof-punctuation-live-{}-{round}", std::process::id())) });
            let req = CheckRequest { app: "whatsapp.root".into(), ..CheckRequest::new(&text) };
            let result = engine.check(&req);
            assert!(result.model_error.is_none(), "{:?}", result.model_error);
            assert_eq!(result.corrected, expected, "live model round {round}");
            if round > 0 { assert!(result.suggestions.is_empty(), "{:?}", result.suggestions); }
            text = engine.accept(&req, &result, &result.suggestions);
            assert_eq!(text, expected);
            let proof = engine.proofread(&CheckRequest { text: text.clone(), ..req }, "");
            assert!(proof.model_error.is_none(), "{:?}", proof.model_error);
            assert!(proof.chunks.iter().all(|c| c.original == c.proposed));
        }
    }
}
