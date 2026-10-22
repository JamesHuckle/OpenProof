//! Known local models and runtimes, with download locations.

#[derive(Debug, Clone, Copy)]
pub struct ModelInfo {
    /// Short id used on the command line.
    pub id: &'static str,
    pub file: &'static str,
    pub url: &'static str,
    pub size_mb: u32,
    pub note: &'static str,
}

/// Chosen from the October 2026 benchmark (see README, "Choosing the model").
pub const DEFAULT_MODEL: ModelInfo = MODELS[0];

pub const MODELS: &[ModelInfo] = &[
    ModelInfo {
        id: "gemma4-e2b",
        file: "gemma-4-E2B-it-Q4_K_M.gguf",
        url: "https://huggingface.co/unsloth/gemma-4-E2B-it-GGUF/resolve/main/gemma-4-E2B-it-Q4_K_M.gguf",
        size_mb: 3107,
        note: "Default. Fixed 97% of errors with no false alarms; ~1.1 s/sentence on CPU, ~285 MB private RAM",
    },
    ModelInfo {
        id: "gemma4-e4b",
        file: "gemma-4-E4B-it-Q4_K_M.gguf",
        url: "https://huggingface.co/unsloth/gemma-4-E4B-it-GGUF/resolve/main/gemma-4-E4B-it-Q4_K_M.gguf",
        size_mb: 4977,
        note: "98% fixed, 3% false alarms; about twice as slow as E2B, ~365 MB private RAM",
    },
    ModelInfo {
        id: "qwen3.5-4b",
        file: "Qwen3.5-4B-Q4_K_M.gguf",
        url: "https://huggingface.co/unsloth/Qwen3.5-4B-GGUF/resolve/main/Qwen3.5-4B-Q4_K_M.gguf",
        size_mb: 2741,
        note: "88% fixed, no false alarms; ~2.4 s/sentence on CPU, ~675 MB private RAM",
    },
    ModelInfo {
        id: "qwen3.5-2b",
        file: "Qwen3.5-2B-Q4_K_M.gguf",
        url: "https://huggingface.co/unsloth/Qwen3.5-2B-GGUF/resolve/main/Qwen3.5-2B-Q4_K_M.gguf",
        size_mb: 1222,
        note: "Smaller download. 80% fixed, 5% false alarms; ~1 s/sentence, ~430 MB private RAM",
    },
    ModelInfo {
        id: "qwen3.5-0.8b",
        file: "Qwen3.5-0.8B-Q4_K_M.gguf",
        url: "https://huggingface.co/unsloth/Qwen3.5-0.8B-GGUF/resolve/main/Qwen3.5-0.8B-Q4_K_M.gguf",
        size_mb: 508,
        note: "Lite. ~50% fixed, no false alarms, ~0.4 s/sentence; for old PCs",
    },
];

pub fn find(id_or_file: &str) -> Option<&'static ModelInfo> {
    MODELS.iter().find(|m| m.id.eq_ignore_ascii_case(id_or_file) || m.file.eq_ignore_ascii_case(id_or_file))
}

/// llama.cpp build used by `openproof setup`.
pub const LLAMA_CPP_TAG: &str = "b11815";

pub fn llama_cpp_asset(gpu: bool) -> Option<(String, &'static str)> {
    let flavour = if gpu { "vulkan" } else { "cpu" };
    let name = if cfg!(all(windows, target_arch = "x86_64")) {
        format!("llama-{LLAMA_CPP_TAG}-bin-win-{flavour}-x64.zip")
    } else if cfg!(all(windows, target_arch = "aarch64")) {
        format!("llama-{LLAMA_CPP_TAG}-bin-win-{flavour}-arm64.zip")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        if gpu {
            format!("llama-{LLAMA_CPP_TAG}-bin-ubuntu-vulkan-x64.tar.gz")
        } else {
            format!("llama-{LLAMA_CPP_TAG}-bin-ubuntu-x64.tar.gz")
        }
    } else {
        return None;
    };
    Some((
        format!("https://github.com/ggml-org/llama.cpp/releases/download/{LLAMA_CPP_TAG}/{name}"),
        flavour,
    ))
}
