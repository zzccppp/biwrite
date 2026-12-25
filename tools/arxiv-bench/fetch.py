#!/usr/bin/env python3
"""Fetch a diverse local corpus of real arXiv LaTeX sources for BiWrite testing.

Uses only the Python 3 standard library (zero extra dependencies) and writes
everything under `temp/arxiv-corpus/` (git-ignored). Respects arXiv's polite
rate limits and resumes cleanly across runs.

Examples:
    python3 tools/arxiv-bench/fetch.py --per-category 3
    python3 tools/arxiv-bench/fetch.py --preset ai-tables --target-total 300
    python3 tools/arxiv-bench/fetch.py --categories cs.LG,math.OC --per-category 5
    python3 tools/arxiv-bench/fetch.py --ids 2401.00001,2405.00002
"""

from __future__ import annotations

import argparse
import gzip
import io
import json
import os
import re
import shutil
import sys
import tarfile
import time
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET
from datetime import datetime, timezone
from pathlib import Path

DEFAULT_CATEGORIES = ["cs.LG", "cs.CL", "cs.CV", "math.OC", "quant-ph", "stat.ML"]

# AI-focused query specs biased toward empirical/benchmark/ablation papers with
# complex multi-column tables, plus math/theory-heavy ML papers.
AI_TABLE_QUERIES: list[tuple[str, str]] = [
    ("cs.LG-tables", "cat:cs.LG AND (abs:benchmark OR abs:ablation OR abs:evaluation)"),
    ("cs.CL-tables", "cat:cs.CL AND (abs:benchmark OR abs:ablation OR abs:evaluation)"),
    ("cs.CV-tables", "cat:cs.CV AND (abs:benchmark OR abs:ablation OR abs:comparison)"),
    ("cs.AI-tables", "cat:cs.AI AND (abs:benchmark OR abs:evaluation OR abs:ablation)"),
    ("cs.RO-tables", "cat:cs.RO AND (abs:benchmark OR abs:ablation OR abs:evaluation)"),
    ("stat.ML", "cat:stat.ML"),
    ("cs.LG", "cat:cs.LG"),
    ("cs.CL", "cat:cs.CL"),
    ("cs.CV", "cat:cs.CV"),
    ("cs.AI", "cat:cs.AI"),
]

DEFAULT_OUT = Path("temp/arxiv-corpus")
USER_AGENT = "BiWrite-ArxivBench/0.2 (local LaTeX parser & build regression harness)"
ATOM_NS = {"atom": "http://www.w3.org/2005/Atom"}
MAX_EXTRACT_BYTES = 80 * 1024 * 1024  # 80 MB safety cap per paper
MAX_EXTRACT_FILES = 500

RE_TABLE_ENV = re.compile(r"\\begin\{(?:table|table\*|tabular|tabular\*|tabularx|tabulary|longtable|sidewaystable|wraptable|threeparttable)\}")
RE_COMPLEX_TABLE = re.compile(
    r"\\(?:multicolumn|multirow|cmidrule|resizebox|adjustbox|makecell|cellcolor|rowcolor|thead)\b"
    r"|\\begin\{(?:tabularx|tabulary|longtable|sidewaystable|threeparttable|subtable)\}"
)
RE_MATH_ENV = re.compile(r"\\begin\{(?:equation|align|alignat|gather|multline|flalign|eqnarray|cases|dcases|subequations)\*?\}")
RE_MACRO_DEF = re.compile(r"\\(?:newcommand|renewcommand|providecommand|DeclareRobustCommand|NewDocumentCommand|newenvironment|def)\b")


def polite_get(url: str, timeout: float = 45.0, retries: int = 4) -> bytes:
    """HTTP GET with polite User-Agent and exponential backoff on 429/5xx."""
    last_err: Exception | None = None
    for attempt in range(retries):
        req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                return resp.read()
        except urllib.error.HTTPError as e:
            last_err = e
            if e.code in (429, 500, 502, 503, 504) and attempt + 1 < retries:
                wait = 6.0 * (2**attempt)
                print(f"  HTTP {e.code} for {url}; backing off {wait:.0f}s...", file=sys.stderr, flush=True)
                time.sleep(wait)
                continue
            raise
        except Exception as e:
            last_err = e
            if attempt + 1 < retries:
                wait = 4.0 * (2**attempt)
                print(f"  Network error ({e}); retrying in {wait:.0f}s...", file=sys.stderr, flush=True)
                time.sleep(wait)
                continue
            raise
    assert last_err is not None
    raise last_err


def normalize_arxiv_id(raw: str) -> str:
    """Extract canonical arXiv id (without version suffix) from URL or id string."""
    s = raw.strip()
    s = re.sub(r"^https?://arxiv\.org/(abs|e-print|src|pdf)/", "", s)
    s = re.sub(r"\.pdf$", "", s)
    s = re.sub(r"v\d+$", "", s)
    return s.strip("/")


def query_arxiv(label: str, search_query: str, max_results: int, start: int = 0) -> list[dict[str, str]]:
    """Query arXiv Atom API for recent papers matching `search_query`."""
    params = urllib.parse.urlencode(
        {
            "search_query": search_query,
            "start": str(start),
            "max_results": str(max_results),
            "sortBy": "submittedDate",
            "sortOrder": "descending",
        }
    )
    url = f"https://export.arxiv.org/api/query?{params}"
    xml_bytes = polite_get(url)
    root = ET.fromstring(xml_bytes)
    entries: list[dict[str, str]] = []
    for entry in root.findall("atom:entry", ATOM_NS):
        id_el = entry.find("atom:id", ATOM_NS)
        title_el = entry.find("atom:title", ATOM_NS)
        if id_el is None or not id_el.text:
            continue
        arxiv_id = normalize_arxiv_id(id_el.text)
        title = re.sub(r"\s+", " ", (title_el.text or "").strip()) if title_el is not None else ""
        entries.append({"id": arxiv_id, "category": label, "title": title})
    return entries


def safe_dir_name(arxiv_id: str) -> str:
    return arxiv_id.replace("/", "_")


def safe_extract_tar(raw: bytes, dest: Path) -> None:
    """Safely extract tar archive (auto-detecting gzip/bzip2/xz/plain tar)."""
    dest_resolved = dest.resolve()
    total_bytes = 0
    file_count = 0
    with tarfile.open(fileobj=io.BytesIO(raw), mode="r:*") as tf:
        for member in tf.getmembers():
            if not (member.isfile() or member.isdir()):
                continue
            rel = Path(member.name)
            if rel.is_absolute() or ".." in rel.parts:
                continue
            target = (dest_resolved / rel).resolve()
            if not (target == dest_resolved or str(target).startswith(str(dest_resolved) + os.sep)):
                continue
            if member.isdir():
                target.mkdir(parents=True, exist_ok=True)
                continue
            file_count += 1
            if file_count > MAX_EXTRACT_FILES:
                break
            if member.size < 0 or total_bytes + member.size > MAX_EXTRACT_BYTES:
                continue
            target.parent.mkdir(parents=True, exist_ok=True)
            src = tf.extractfile(member)
            if src is None:
                continue
            data = src.read(MAX_EXTRACT_BYTES - total_bytes)
            total_bytes += len(data)
            target.write_bytes(data)


def unpack_source(raw: bytes, dest: Path) -> str:
    """Unpack arXiv e-print payload into `dest`. Returns status string."""
    if raw.startswith(b"%PDF-"):
        return "pdf_only"

    dest.mkdir(parents=True, exist_ok=True)

    try:
        safe_extract_tar(raw, dest)
    except (tarfile.TarError, EOFError, OSError):
        if raw.startswith(b"\x1f\x8b"):
            try:
                inner = gzip.decompress(raw)
                if inner.startswith(b"%PDF-"):
                    shutil.rmtree(dest, ignore_errors=True)
                    return "pdf_only"
                (dest / "main.tex").write_bytes(inner[:MAX_EXTRACT_BYTES])
            except OSError:
                shutil.rmtree(dest, ignore_errors=True)
                return "unpack_error"
        else:
            if b"\\documentclass" in raw or b"\\begin{document}" in raw or b"\\section" in raw:
                (dest / "main.tex").write_bytes(raw[:MAX_EXTRACT_BYTES])
            else:
                shutil.rmtree(dest, ignore_errors=True)
                return "unknown_format"

    tex_files = list(dest.rglob("*.tex"))
    if not tex_files:
        shutil.rmtree(dest, ignore_errors=True)
        return "no_tex"
    return "ok"


def analyze_paper(dest: Path) -> dict[str, int]:
    """Compute LaTeX structural complexity stats (tables, math envs, macros, lines)."""
    tex_files = [p for p in dest.rglob("*.tex") if not any(part.startswith(".") for part in p.relative_to(dest).parts)]
    table_count = 0
    complex_table_count = 0
    math_env_count = 0
    macro_def_count = 0
    total_lines = 0
    for p in tex_files:
        try:
            text = p.read_text(encoding="utf-8", errors="ignore")
        except OSError:
            continue
        total_lines += text.count("\n") + 1
        table_count += len(RE_TABLE_ENV.findall(text))
        complex_table_count += len(RE_COMPLEX_TABLE.findall(text))
        math_env_count += len(RE_MATH_ENV.findall(text))
        macro_def_count += len(RE_MACRO_DEF.findall(text))
    return {
        "texFiles": len(tex_files),
        "totalLines": total_lines,
        "tableCount": table_count,
        "complexTableCount": complex_table_count,
        "mathEnvCount": math_env_count,
        "macroDefCount": macro_def_count,
    }


def load_manifest(path: Path) -> dict[str, dict]:
    if not path.is_file():
        return {}
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
        if isinstance(data, dict) and isinstance(data.get("papers"), list):
            return {p["id"]: p for p in data["papers"] if "id" in p}
    except Exception:
        pass
    return {}


def save_manifest(path: Path, papers: dict[str, dict]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "updatedAt": datetime.now(timezone.utc).isoformat(),
        "papers": sorted(papers.values(), key=lambda p: (p.get("category", ""), p["id"])),
    }
    path.write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description="Fetch local arXiv LaTeX corpus for BiWrite testing.")
    parser.add_argument(
        "--out",
        type=Path,
        default=Path(os.environ.get("BIWRITE_ARXIV_DIR", str(DEFAULT_OUT))),
        help="Output corpus directory (default: temp/arxiv-corpus or $BIWRITE_ARXIV_DIR)",
    )
    parser.add_argument(
        "--preset",
        choices=["default", "ai-tables"],
        default="default",
        help="Preset query set: 'default' (6 mixed domains) or 'ai-tables' (AI papers rich in complex tables & math)",
    )
    parser.add_argument(
        "--categories",
        default=",".join(DEFAULT_CATEGORIES),
        help="Comma-separated arXiv categories to sample (used when --preset default)",
    )
    parser.add_argument(
        "--per-category",
        type=int,
        default=3,
        help="Target number of TeX papers per category/query (default: 3)",
    )
    parser.add_argument(
        "--target-total",
        type=int,
        default=0,
        help="Optional overall target number of usable papers in the corpus (overrides per-category cap when > 0)",
    )
    parser.add_argument(
        "--start",
        type=int,
        default=0,
        help="Start offset for arXiv API pagination (default: 0)",
    )
    parser.add_argument(
        "--ids",
        default="",
        help="Optional comma-separated explicit arXiv IDs to fetch instead of querying categories",
    )
    parser.add_argument(
        "--api-delay",
        type=float,
        default=3.2,
        help="Seconds between arXiv API metadata queries (default: 3.2, >= 3s per arXiv guidelines)",
    )
    parser.add_argument(
        "--delay",
        type=float,
        default=2.0,
        help="Seconds between e-print downloads (default: 2.0, with exponential backoff on 429/5xx)",
    )
    parser.add_argument(
        "--reindex-only",
        action="store_true",
        help="Only recompute complexity stats in manifest.json for already downloaded papers",
    )
    args = parser.parse_args()

    out_dir: Path = args.out
    papers_dir = out_dir / "papers"
    manifest_path = out_dir / "manifest.json"
    out_dir.mkdir(parents=True, exist_ok=True)
    papers_dir.mkdir(parents=True, exist_ok=True)

    manifest = load_manifest(manifest_path)

    # Backfill complexity stats for existing papers in manifest.
    for aid, entry in list(manifest.items()):
        if entry.get("status") == "ok" and entry.get("dir"):
            pdir = papers_dir / entry["dir"]
            if pdir.is_dir() and "complexTableCount" not in entry:
                entry.update(analyze_paper(pdir))
    save_manifest(manifest_path, manifest)

    if args.reindex_only:
        print(f"Reindexed {len(manifest)} entries in {manifest_path}")
        return 0

    api_delay = max(3.0, args.api_delay)
    dl_delay = max(1.0, args.delay)

    def current_ok_total() -> int:
        return sum(
            1
            for p in manifest.values()
            if p.get("status") == "ok" and (papers_dir / p.get("dir", "")).is_dir()
        )

    if args.target_total > 0 and current_ok_total() >= args.target_total:
        print(f"Already have {current_ok_total()} usable papers (>= target {args.target_total}).")
        return 0

    candidates: list[dict[str, str]] = []
    seen_candidate_ids: set[str] = set()

    if args.ids.strip():
        for raw_id in args.ids.split(","):
            aid = normalize_arxiv_id(raw_id)
            if aid and aid not in seen_candidate_ids:
                seen_candidate_ids.add(aid)
                candidates.append({"id": aid, "category": "explicit", "title": ""})
    else:
        if args.preset == "ai-tables":
            queries = AI_TABLE_QUERIES
        else:
            queries = [(c.strip(), f"cat:{c.strip()}") for c in args.categories.split(",") if c.strip()]

        per_q_quota = (
            max((args.target_total // len(queries)) + 15, 45)
            if args.target_total > 0
            else max(args.per_category * 2 + 2, 6)
        )
        # Interleave results across queries so all AI subfields stay balanced.
        buckets: list[list[dict[str, str]]] = []
        for idx, (label, q) in enumerate(queries):
            print(f"[query {idx + 1}/{len(queries)}] {label} (start={args.start}, max={per_q_quota})...", flush=True)
            if idx > 0:
                time.sleep(api_delay)
            try:
                found = query_arxiv(label, q, max_results=per_q_quota, start=args.start)
                print(f"  got {len(found)} candidates", flush=True)
                buckets.append(found)
            except Exception as e:
                print(f"  failed to query {label}: {e}", file=sys.stderr, flush=True)
                buckets.append([])

        max_len = max((len(b) for b in buckets), default=0)
        for row in range(max_len):
            for b in buckets:
                if row < len(b):
                    item = b[row]
                    if item["id"] not in seen_candidate_ids:
                        seen_candidate_ids.add(item["id"])
                        candidates.append(item)

    ok_per_cat: dict[str, int] = {}
    for p in manifest.values():
        if p.get("status") == "ok" and (papers_dir / p.get("dir", "")).is_dir():
            cat = p.get("category", "")
            ok_per_cat[cat] = ok_per_cat.get(cat, 0) + 1

    fetched_now = 0
    total_ok = current_ok_total()
    print(f"\nStarting download loop: {len(candidates)} unique candidates, current usable={total_ok}, target={args.target_total or 'per-category'}\n", flush=True)

    for item in candidates:
        if args.target_total > 0 and total_ok >= args.target_total:
            break
        aid = item["id"]
        cat = item["category"]
        if not args.ids.strip() and args.target_total <= 0 and ok_per_cat.get(cat, 0) >= args.per_category:
            continue
        existing = manifest.get(aid)
        if existing and (
            existing.get("status") != "ok"
            or (papers_dir / existing.get("dir", "")).is_dir()
        ):
            continue

        time.sleep(dl_delay)
        url = f"https://export.arxiv.org/e-print/{aid}"
        dest_name = safe_dir_name(aid)
        dest = papers_dir / dest_name
        if dest.exists():
            shutil.rmtree(dest, ignore_errors=True)
        try:
            raw = polite_get(url)
            status = unpack_source(raw, dest)
            stats = analyze_paper(dest) if status == "ok" else {"texFiles": 0}
            manifest[aid] = {
                "id": aid,
                "category": cat,
                "title": item.get("title", ""),
                "dir": dest_name if status == "ok" else "",
                "status": status,
                "fetchedAt": datetime.now(timezone.utc).isoformat(),
                **stats,
            }
            if status == "ok":
                ok_per_cat[cat] = ok_per_cat.get(cat, 0) + 1
                fetched_now += 1
                total_ok += 1
                print(
                    f"[ok {total_ok}/{args.target_total or '?'}] {aid} ({cat}) "
                    f"tex={stats['texFiles']} tables={stats['tableCount']} "
                    f"complexTbl={stats['complexTableCount']} math={stats['mathEnvCount']}",
                    flush=True,
                )
            else:
                print(f"[skip] {aid} ({cat}) -> {status}", flush=True)
        except Exception as e:
            manifest[aid] = {
                "id": aid,
                "category": cat,
                "title": item.get("title", ""),
                "dir": "",
                "status": f"error: {e}",
                "texFiles": 0,
                "fetchedAt": datetime.now(timezone.utc).isoformat(),
            }
            print(f"[err] {aid}: {e}", file=sys.stderr, flush=True)
        save_manifest(manifest_path, manifest)

    print(f"\nDone: fetched {fetched_now} new papers; total usable papers in {out_dir}: {total_ok}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
