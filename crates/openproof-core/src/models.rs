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

/// Chosen from the October 2026 benchmark in `bench/README.md`.
pub const DEFAULT_MODEL: ModelInfo = MODELS[0];

pub const MODELS: &[ModelInfo] = &[
    ModelInfo {
        id: "qwen3.5-2b",
        file: "Qwen3.5-2B-Q4_K_M.gguf",
        url: "https://huggingface.co/unsloth/Qwen3.5-2B-GGUF/resolve/main/Qwen3.5-2B-Q4_K_M.gguf",
        size_mb: 1222,
        note: "Default. Fixed 87% of errors with no false alarms; ~1 s/sentence on CPU, ~430 MB private RAM",
    },
    ModelInfo {
        id: "qwen3.5-0.8b",
        file: "Qwen3.5-0.8B-Q4_K_M.gguf",
        url: "https://huggingface.co/unsloth/Qwen3.5-0.8B-GGUF/resolve/main/Qwen3.5-0.8B-Q4_K_M.gguf",
        size_mb: 508,
        note: "Lite. 57% alone (77% with rules), no false alarms, ~0.6 s/sentence; for phones and low-RAM PCs",
    },
    ModelInfo {
        id: "lfm2.5-1.2b",
        file: "LFM2.5-1.2B-Instruct-Q4_K_M.gguf",
        url: "https://huggingface.co/LiquidAI/LFM2.5-1.2B-Instruct-GGUF/resolve/main/LFM2.5-1.2B-Instruct-Q4_K_M.gguf",
        size_mb: 697,
        note: "77% fixed (83% with rules), 1 false alarm; only ~100 MB private RAM",
    },
    ModelInfo {
        id: "gemma3-1b",
        file: "gemma-3-1b-it-Q4_K_M.gguf",
        url: "https://huggingface.co/ggml-org/gemma-3-1b-it-GGUF/resolve/main/gemma-3-1b-it-Q4_K_M.gguf",
        size_mb: 769,
        note: "Not recommended: 15% false alarms",
    },
    ModelInfo {
        id: "lfm2.5-350m",
        file: "LFM2.5-350M-Q4_K_M.gguf",
        url: "https://huggingface.co/LiquidAI/LFM2.5-350M-GGUF/resolve/main/LFM2.5-350M-Q4_K_M.gguf",
        size_mb: 219,
        note: "Not recommended: 43% fixed, 15% false alarms",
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
