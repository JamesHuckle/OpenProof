//! `openproof setup`: downloads the llama.cpp runtime and a model.

use std::io::{Read, Write};
use std::path::Path;

use openproof_core::config::{Config, Paths};
use openproof_core::models;

pub fn run(args: &[String]) -> Result<(), String> {
    let paths = Paths::discover();
    let mut config = Config::load(&paths.config())?;
    let mut model = models::find(&config.llm.model).copied().unwrap_or(models::DEFAULT_MODEL);
    let mut gpu = config.llm.gpu;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--model" => {
                let id = it.next().ok_or("--model needs a name")?;
                model = *models::find(id).ok_or_else(|| format!("unknown model {id}; try one of: {}", ids()))?;
            }
            "--gpu" => gpu = true,
            "--list" => {
                for m in models::MODELS {
                    println!("{:<14} {:>5} MB  {}", m.id, m.size_mb, m.note);
                }
                return Ok(());
            }
            other => return Err(format!("unknown setup option {other}")),
        }
    }

    // Runtime (always the CPU build; the Vulkan build too when --gpu).
    for want_gpu in [false, gpu] {
        let (url, flavour) = models::llama_cpp_asset(want_gpu).ok_or("no prebuilt llama.cpp for this platform; set llm.server to your own llama-server")?;
        let dir = paths.runtime().join(flavour);
        let exe = dir.join(if cfg!(windows) { "llama-server.exe" } else { "llama-server" });
        if exe.exists() {
            println!("runtime ({flavour}) already installed");
            continue;
        }
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let archive = paths.runtime().join(url.rsplit('/').next().unwrap_or("llama.zip"));
        download(&url, &archive)?;
        let status = std::process::Command::new("tar").arg("-xf").arg(&archive).arg("-C").arg(&dir).status().map_err(|e| format!("tar: {e}"))?;
        let _ = std::fs::remove_file(&archive);
        if !status.success() {
            return Err("could not unpack llama.cpp".into());
        }
        // Linux archives unpack into a subfolder.
        if !exe.exists()
            && let Some(found) = find_file(&dir, exe.file_name().unwrap().to_str().unwrap())
            && let Some(parent) = found.parent()
        {
            for entry in std::fs::read_dir(parent).map_err(|e| e.to_string())?.flatten() {
                let _ = std::fs::rename(entry.path(), dir.join(entry.file_name()));
            }
        }
        println!("runtime ({flavour}) installed in {}", dir.display());
    }

    let target = paths.models().join(model.file);
    if target.exists() {
        println!("model {} already downloaded", model.file);
    } else {
        std::fs::create_dir_all(paths.models()).map_err(|e| e.to_string())?;
        download(model.url, &target)?;
    }
    config.llm.model = model.file.to_string();
    config.llm.gpu = gpu;
    config.save(&paths.config())?;
    println!("ready: {} ({}). Settings: {}", model.id, if gpu { "GPU" } else { "CPU" }, paths.config().display());
    Ok(())
}

fn ids() -> String {
    models::MODELS.iter().map(|m| m.id).collect::<Vec<_>>().join(", ")
}

fn find_file(dir: &Path, name: &str) -> Option<std::path::PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(f) = find_file(&p, name) {
                return Some(f);
            }
        } else if p.file_name().is_some_and(|f| f == name) {
            return Some(p);
        }
    }
    None
}

/// Streams `url` to `dest` (via a .part file) with a progress line.
fn download(url: &str, dest: &Path) -> Result<(), String> {
    println!("downloading {url}");
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_connect(Some(std::time::Duration::from_secs(30))).build().into();
    let mut resp = agent.get(url).call().map_err(|e| format!("{url}: {e}"))?;
    let total: u64 = resp.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()).unwrap_or(0);
    let part = dest.with_extension("part");
    let mut file = std::fs::File::create(&part).map_err(|e| e.to_string())?;
    let mut reader = resp.body_mut().with_config().limit(u64::MAX).reader();
    let mut buf = vec![0u8; 1 << 20];
    let (mut done, mut last_pct) = (0u64, u64::MAX);
    loop {
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        done += n as u64;
        if total > 0 && done * 100 / total != last_pct {
            last_pct = done * 100 / total;
            print!("\r  {last_pct:>3}% of {} MB", total / 1_000_000);
            let _ = std::io::stdout().flush();
        }
    }
    println!();
    drop(file);
    std::fs::rename(&part, dest).map_err(|e| e.to_string())
}
