#!/usr/bin/env python3
"""Fetch a diverse local corpus of real arXiv LaTeX sources for BiWrite testing.

Uses only the Python 3 standard library (zero extra dependencies) and writes
everything under `temp/arxiv-corpus/` (git-ignored). Respects arXiv's polite
rate limit (>= 3s between requests) and resumes cleanly across runs.

Examples:
    python3 tools/arxiv-bench/fetch.py --per-category 3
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
DEFAULT_OUT = Path("temp/arxiv-corpus")
USER_AGENT = "BiWrite-ArxivBench/0.1 (local LaTeX parser & build regression harness)"
ATOM_NS = {"atom": "http://www.w3.org/2005/Atom"}
MAX_EXTRACT_BYTES = 80 * 1024 * 1024  # 80 MB safety cap per paper
MAX_EXTRACT_FILES = 500


def polite_get(url: str, timeout: float = 45.0, retries: int = 3) -> bytes:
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
                wait = 5.0 * (2**attempt)
                print(f"  HTTP {e.code} for {url}; backing off {wait:.0f}s...", file=sys.stderr)
                time.sleep(wait)
                continue
            raise
        except Exception as e:
            last_err = e
            if attempt + 1 < retries:
                wait = 3.0 * (2**attempt)
                print(f"  Network error ({e}); retrying in {wait:.0f}s...", file=sys.stderr)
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


def query_category(category: str, max_results: int, start: int = 0) -> list[dict[str, str]]:
    """Query arXiv Atom API for recent papers in `category`."""
    params = urllib.parse.urlencode(
        {
            "search_query": f"cat:{category}",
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
        entries.append({"id": arxiv_id, "category": category, "title": title})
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
            # Only regular files and directories; skip symlinks, hardlinks, devices.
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

    # 1. Try tar archive (tar.gz, tar.bz2, tar.xz, or plain tar).
    try:
        safe_extract_tar(raw, dest)
    except (tarfile.TarError, EOFError, OSError):
        # 2. Single gzipped .tex file.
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
            # 3. Plain single .tex source.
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
        "--categories",
        default=",".join(DEFAULT_CATEGORIES),
        help="Comma-separated arXiv categories to sample",
    )
    parser.add_argument(
        "--per-category",
        type=int,
        default=3,
        help="Target number of TeX papers per category (default: 3)",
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
        "--delay",
        type=float,
        default=3.2,
        help="Seconds to sleep between arXiv requests (default: 3.2, >= 3s per arXiv guidelines)",
    )
    args = parser.parse_args()

    out_dir: Path = args.out
    papers_dir = out_dir / "papers"
    manifest_path = out_dir / "manifest.json"
    out_dir.mkdir(parents=True, exist_ok=True)
    papers_dir.mkdir(parents=True, exist_ok=True)

    manifest = load_manifest(manifest_path)
    delay = max(3.0, args.delay)

    candidates: list[dict[str, str]] = []
    if args.ids.strip():
        for raw_id in args.ids.split(","):
            aid = normalize_arxiv_id(raw_id)
            if aid:
                candidates.append({"id": aid, "category": "explicit", "title": ""})
    else:
        categories = [c.strip() for c in args.categories.split(",") if c.strip()]
        for idx, cat in enumerate(categories):
            # Over-fetch slightly so skipping pdf_only papers still meets per-category quota.
            want = max(args.per_category * 2 + 2, 6)
            print(f"[query] {cat} (start={args.start}, max={want})...")
            if idx > 0:
                time.sleep(delay)
            try:
                found = query_category(cat, max_results=want, start=args.start)
                candidates.extend(found)
            except Exception as e:
                print(f"  failed to query {cat}: {e}", file=sys.stderr)

    # Track how many `ok` papers we already have per category.
    ok_per_cat: dict[str, int] = {}
    for p in manifest.values():
        if p.get("status") == "ok" and (papers_dir / p.get("dir", "")).is_dir():
            cat = p.get("category", "")
            ok_per_cat[cat] = ok_per_cat.get(cat, 0) + 1

    fetched_now = 0
    for item in candidates:
        aid = item["id"]
        cat = item["category"]
        if not args.ids.strip() and ok_per_cat.get(cat, 0) >= args.per_category:
            continue
        existing = manifest.get(aid)
        if existing and (
            existing.get("status") != "ok"
            or (papers_dir / existing.get("dir", "")).is_dir()
        ):
            print(f"[skip] {aid} ({existing.get('status')})")
            continue

        time.sleep(delay)
        url = f"https://export.arxiv.org/e-print/{aid}"
        print(f"[fetch] {aid} ({cat}) -> {url}")
        dest_name = safe_dir_name(aid)
        dest = papers_dir / dest_name
        if dest.exists():
            shutil.rmtree(dest, ignore_errors=True)
        try:
            raw = polite_get(url)
            status = unpack_source(raw, dest)
            tex_rel = (
                sorted(str(p.relative_to(dest)) for p in dest.rglob("*.tex"))
                if status == "ok"
                else []
            )
            manifest[aid] = {
                "id": aid,
                "category": cat,
                "title": item.get("title", ""),
                "dir": dest_name if status == "ok" else "",
                "status": status,
                "texFiles": len(tex_rel),
                "fetchedAt": datetime.now(timezone.utc).isoformat(),
            }
            if status == "ok":
                ok_per_cat[cat] = ok_per_cat.get(cat, 0) + 1
                fetched_now += 1
                print(f"  ok ({len(tex_rel)} .tex files)")
            else:
                print(f"  skipped ({status})")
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
            print(f"  error: {e}", file=sys.stderr)
        save_manifest(manifest_path, manifest)

    total_ok = sum(
        1
        for p in manifest.values()
        if p.get("status") == "ok" and (papers_dir / p.get("dir", "")).is_dir()
    )
    print(f"\nDone: fetched {fetched_now} new papers; total usable papers in {out_dir}: {total_ok}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
