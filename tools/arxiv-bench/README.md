# BiWrite arXiv LaTeX Corpus Harness

Automated local regression, A/B engine comparison, and live LLM stress-testing harness built on real arXiv LaTeX sources.
All downloaded papers, scratch builds, and generated reports live under `temp/arxiv-corpus/`
(git-ignored) and are never committed to the repository.

## 1. Fetch a local corpus (zero external Python dependencies)

```bash
# Quick multi-domain sample (~18 papers):
python3 tools/arxiv-bench/fetch.py --per-category 3

# Large AI corpus biased toward complex tables & math (~300 papers):
python3 tools/arxiv-bench/fetch.py --preset ai-tables --target-total 300

# Specific categories or IDs:
python3 tools/arxiv-bench/fetch.py --categories cs.LG,cs.CL,math.OC --per-category 10
python3 tools/arxiv-bench/fetch.py --ids 2401.00001,2405.00002
```

Set `BIWRITE_ARXIV_DIR=/path/to/corpus` to store the corpus outside `temp/arxiv-corpus/`.

## 2. Run Level 1: Segmentation, Leak Detection, Protection & Round-trip (fast, offline)

```bash
cargo test --release -p biwrite-latex --test arxiv_corpus arxiv_level1 -- --ignored --nocapture
```

Set `BIWRITE_ARXIV_STRICT=1` to fail the test if any leak or compose issue is found.

## 3. Run Level 2: Real English vs Simulated Chinese Mirror Compilation (needs TeX Live)

```bash
cargo test --release -p biwrite-latex --test arxiv_corpus arxiv_level2 -- --ignored --nocapture --test-threads=1
```

Optional env vars: `BIWRITE_ARXIV_LIMIT=10`, `BIWRITE_ARXIV_TIMEOUT_SECS=60`.

## 4. Run Level 3: Fault Injection & Mirror Diagnosis Accuracy (needs TeX Live)

```bash
cargo test --release -p biwrite-latex --test arxiv_corpus arxiv_level3 -- --ignored --nocapture --test-threads=1
```

## 5. Run Legacy vs CST Offline A/B Benchmarks (Full Corpus + Top Table-Heavy Compilation)

```bash
# Full corpus Level 1 comparison (Legacy vs CST + merged PreambleIndex):
cargo test --release -p biwrite-latex --test arxiv_ab_offline ab_level1_all_papers_legacy_vs_cst -- --ignored --nocapture

# Top-N complex-table AI papers Level 2 real XeLaTeX compile comparison:
BIWRITE_AB_L2_LIMIT=30 BIWRITE_ARXIV_TIMEOUT_SECS=60 \
  cargo test --release -p biwrite-latex --test arxiv_ab_offline ab_level2_table_heavy_compile_legacy_vs_cst -- --ignored --nocapture --test-threads=1
```

## 6. Run Live DeepSeek API A/B Benchmark (`Legacy` vs `CST`)

Pass `DEEPSEEK_API_KEY` via environment variable only (never commit or log keys):

```bash
DEEPSEEK_API_KEY="sk-..." BIWRITE_DEEPSEEK_PAPERS=10 BIWRITE_DEEPSEEK_MAX_SEGS=35 \
  cargo test --release -p biwrite-latex --test arxiv_ab_deepseek ab_deepseek_live_legacy_vs_cst -- --ignored --nocapture --test-threads=1
```

## 7. Run Frontend Stress Check (`wordCount`, `math`, `format`)

```bash
node tools/arxiv-bench/check_frontend.mjs
```

All reports are written to `temp/arxiv-corpus/reports/`.
