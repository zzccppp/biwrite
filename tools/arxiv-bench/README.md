# BiWrite arXiv LaTeX Corpus Harness

Automated local regression and stress-testing harness built on real arXiv LaTeX sources.
All downloaded papers, scratch builds, and generated reports live under `temp/arxiv-corpus/`
(git-ignored) and are never committed to the repository.

## 1. Fetch a local corpus (zero external Python dependencies)

```bash
# Fetch 3 recent TeX papers per category across 6 domains (~18 papers total):
python3 tools/arxiv-bench/fetch.py --per-category 3

# Or fetch more / specific categories / specific IDs:
python3 tools/arxiv-bench/fetch.py --categories cs.LG,cs.CL,math.OC --per-category 10
python3 tools/arxiv-bench/fetch.py --ids 2401.00001,2405.00002
```

Set `BIWRITE_ARXIV_DIR=/path/to/corpus` to store the corpus outside `temp/arxiv-corpus/`.

## 2. Run Level 1: Segmentation, Leak Detection, Protection & Round-trip (fast, offline)

```bash
cargo test -p biwrite-latex --test arxiv_corpus arxiv_level1 -- --ignored --nocapture
```

Checks every `.tex` file in the corpus for:
- Segmentation invariants (ordered, disjoint, full non-blank coverage, `content ⊆ range`)
- **Leak detector**: finds unprotected `\begin{equation}`/`\end{equation}`/`\begin{tabular}`/etc.,
  unbalanced `{`/`}`, bare `&` alignment tabs, and dangling wrapper lines inside translatable prose
- `Protector` mask/restore fidelity and `compose` EN → simulated ZH → EN byte-exact round-trip

Set `BIWRITE_ARXIV_STRICT=1` to fail the test if any leak or compose issue is found.

## 3. Run Level 2: Real English vs Simulated Chinese Mirror Compilation (needs TeX Live)

```bash
cargo test -p biwrite-latex --test arxiv_corpus arxiv_level2 -- --ignored --nocapture --test-threads=1
```

Compiles each paper's original English baseline and compares it against a simulated Chinese
mirror built with `compose_mapped` + `with_chinese` + XeLaTeX/LuaLaTeX, separating:
- `PASS` (English & simulated Chinese both build cleanly)
- `MIRROR_SEGMENT_REGRESSION` (English builds, new error inside translated segments)
- `MIRROR_PREAMBLE_COMPAT` (English builds, XeLaTeX/`ctex` preamble compatibility conflict)
- `EN_FAILED` (original paper does not compile on local TeX Live)

Optional env vars: `BIWRITE_ARXIV_LIMIT=10`, `BIWRITE_ARXIV_TIMEOUT_SECS=60`.

## 4. Run Level 3: Fault Injection & Mirror Diagnosis Accuracy (needs TeX Live)

```bash
cargo test -p biwrite-latex --test arxiv_corpus arxiv_level3 -- --ignored --nocapture --test-threads=1
```

Injects realistic translation syntax errors (unescaped `_`, unescaped `&`, unbalanced `{`) into
compiling papers and verifies `mirror_repair::classify_errors` localization accuracy and
`validate_segment_fix` guardrails.

## 5. Run Frontend Stress Check (`wordCount`, `math`, `format`)

```bash
node tools/arxiv-bench/check_frontend.mjs
```

Reports are written to `temp/arxiv-corpus/reports/`.
