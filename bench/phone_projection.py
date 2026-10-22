"""Projects per-sentence latency on a Galaxy S26 Ultra (Snapdragon 8 Elite Gen 5
for Galaxy) from our measured tokens per sentence and Qualcomm's published
llama.cpp (q4_0, 512 context) speeds for that chip.

Source: Qualcomm AI Hub model cards on Hugging Face (qualcomm/<model>),
runtime GENIEX_LLAMACPP, retrieved 2026-10-22. Each card lists three
configurations; we report the slowest and the fastest. Prefill speed is
512 tokens divided by the time to first token for a 512-token prompt.
Qwen3.5-4B has no card; Qwen3-4B (same size) stands in for it.

usage: python bench/phone_projection.py bench/results/v3-*-cpu.json
"""

import json
import sys

# model file prefix -> (decode tok/s per config, TTFT in s for 512 prompt tokens per config, source card)
PHONE = {
    "Qwen3.5-0.8B": ([80.93, 61.98, 45.72], [0.826, 0.423, 0.438], "qualcomm/Qwen3.5-0.8B"),
    "Qwen3.5-2B": ([40.24, 35.39, 30.44], [1.56, 0.85, 0.56], "qualcomm/Qwen3.5-2B"),
    "Qwen3.5-4B": ([19.91, 21.02, 21.71], [4.78, 2.09, 0.43], "qualcomm/Qwen3-4B (stand-in)"),
    "gemma-4-E2B": ([31.71, 31.80, 33.70], [2.11, 1.13, 0.27], "qualcomm/Gemma-4-E2B-it"),
    "gemma-4-E4B": ([16.95, 17.15, 17.60], [5.47, 2.20, 0.46], "qualcomm/Gemma-4-E4B-it"),
}

# A longer everyday sentence (about 20 words) for comparison with the benchmark average.
LONG = (32, 30)


def latency(prompt_tokens, gen_tokens, decode, ttft):
    times = [prompt_tokens / (512 / t) + gen_tokens / d for d, t in zip(decode, ttft)]
    return min(times), max(times)


def main(paths):
    rows = {}
    for path in paths:
        for m in json.load(open(path, encoding="utf-8"))["models"]:
            u = m["usage"]
            r = rows.setdefault(m["model"], {"p": 0, "g": 0, "n": 0, "laptop_ms": [], "fixed": 0, "errors": 0, "fp": 0, "clean": 0})
            r["p"] += u["prompt_tokens"]
            r["g"] += u["generated_tokens"]
            r["n"] += u["requests"]
            r["laptop_ms"].append(m["mean_ms"])
            s = m["score"]
            r["fixed"] += s["fixed"]
            r["errors"] += s["errors"]
            r["fp"] += s["false_positives"]
            r["clean"] += s["clean"]
    print("| Model | Fixed | False alarms | Laptop CPU s/sentence | S26 Ultra s/sentence (benchmark avg) | S26 Ultra s/sentence (20-word sentence) | Phone speed source |")
    print("|---|---|---|---|---|---|---|")
    for model, r in rows.items():
        key = next((k for k in PHONE if model.startswith(k)), None)
        p, g = r["p"] / r["n"], r["g"] / r["n"]
        laptop = sum(r["laptop_ms"]) / len(r["laptop_ms"]) / 1000
        if key:
            d, t, src = PHONE[key]
            lo, hi = latency(p, g, d, t)
            lo2, hi2 = latency(*LONG, d, t)
            phone, phone_long = f"{lo:.2f}-{hi:.2f}", f"{lo2:.2f}-{hi2:.2f}"
        else:
            phone = phone_long = src = "n/a"
        print(
            f"| {model} | {r['fixed']}/{r['errors']} ({100 * r['fixed'] / r['errors']:.0f}%) | {r['fp']}/{r['clean']} "
            f"| {laptop:.2f} | {phone} | {phone_long} | {src} |"
        )
    print(f"\nTokens per benchmark sentence: ~{p:.0f} prompt (the system prompt is cached) and ~{g:.0f} generated.")


if __name__ == "__main__":
    main(sys.argv[1:])
