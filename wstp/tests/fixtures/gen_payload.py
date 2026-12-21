#!/usr/bin/env python3
"""Generate reproducible position-dependent test payloads and a manifest.

The payloads are generated once into a cache directory and reused by the
communication tests.  They are NOT committed to git (see .gitignore); this
script and the manifest format/repro are the git-managed parts.

Design:
  * Different fixed seeds for payload-a (client->server) and payload-b
    (server->client), so the independent bidirectional mode uses distinct data.
  * Python's seeded Mersenne Twister via random.Random(seed).randbytes(chunk)
    is fast (C implementation) and produces reproducible, position-dependent,
    non-repeating bytes.  All 256 byte values are checked and recorded.
  * One pass generates the file, the full SHA-256, the SHA-256 at every
    1 MiB boundary (also covering the requested prefix sizes), and verifies
    the byte set.  hashlib is not asked to re-read the file.
  * Same seeds + chunk size + size_each reproduce the same files/manifest.
    The manifest records the generation conditions so the cache can be
    verified instead of regenerated per test.

Usage:
  python3 gen_payload.py --dir wstp/tests/cache/payloads \
      --size-each 1073741824 --seed-a 0xA11CE --seed-b 0xB0B \
      --chunk 8388608

The generated payload-a.bin/payload-b.bin are large and gitignored.  The
manifest is regenerated with the data; the harness verifies the data against
it and reuses it.  Do not regenerate per test.
"""
import argparse
import hashlib
import json
import os
import random
import shutil
import sys
import time
from pathlib import Path

DEFAULT_SIZES = [
    1 << 20, 4 << 20, 8 << 20, 16 << 20, 20 << 20, 24 << 20,
    32 << 20, 64 << 20, 128 << 20, 256 << 20, 512 << 20, 1024 << 20,
]


def generate_one(path: Path, size: int, seed: int, chunk: int, progress_mib: int):
    if chunk % (progress_mib * 1024 * 1024) != 0:
        sys.exit("chunk must be a multiple of --progress-mib")
    rng = random.Random(seed)
    progress_step = progress_mib * 1024 * 1024
    full = hashlib.sha256()
    progress = {}
    seen_bytes = set()
    written = 0
    t0 = time.monotonic()
    with path.open("wb") as f:
        while written < size:
            n = min(chunk, size - written)
            data = rng.randbytes(n)
            f.write(data)
            pos = 0
            while pos < n:
                piece_n = min(progress_step, n - pos)
                piece = data[pos:pos + piece_n]
                full.update(piece)
                seen_bytes.update(piece)
                pos += piece_n
                if (written + pos) % progress_step == 0:
                    progress[(written + pos) // (1024 * 1024)] = full.hexdigest()
            written += n
    return {
        "path": path.name,
        "size": size,
        "sha256": full.hexdigest(),
        "progress_mib": progress_mib,
        "progress_sha256": {str(k): v for k, v in sorted(progress.items())},
        "byte_values_present": len(seen_bytes),
        "generated_sec": round(time.monotonic() - t0, 3),
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dir", default="/home/makoto/wstp-work/payloads")
    ap.add_argument("--size-each", type=int, default=1024 * 1024 * 1024)
    ap.add_argument("--seed-a", type=lambda x: int(x, 0), default=0xA11CE)
    ap.add_argument("--seed-b", type=lambda x: int(x, 0), default=0xB0B)
    ap.add_argument("--chunk", type=int, default=8 * 1024 * 1024)
    ap.add_argument("--progress-mib", type=int, default=1)
    ap.add_argument("--sizes", default=",".join(str(x) for x in DEFAULT_SIZES))
    ap.add_argument("--force", action="store_true")
    args = ap.parse_args()

    out = Path(args.dir)
    out.mkdir(parents=True, exist_ok=True)
    manifest_path = out / "payload-manifest.json"
    sizes = [int(x) for x in args.sizes.split(",") if x]
    if not sizes or sizes[-1] > args.size_each:
        sys.exit("requested size exceeds --size-each")

    needed = args.size_each * 2 + 1024 * 1024
    free = shutil.disk_usage(out).free
    if free < needed and not args.force:
        sys.exit(f"not enough free space: need~{needed} bytes, have {free}")

    existing = None
    if manifest_path.exists() and not args.force:
        try:
            existing = json.loads(manifest_path.read_text())
        except Exception:
            existing = None
    if existing and not args.force:
        # Reuse only if the recorded conditions match the request and the
        # files are present with the recorded full SHA/size.
        ok = (
            existing.get("size_each") == args.size_each
            and existing.get("seed_a") == args.seed_a
            and existing.get("seed_b") == args.seed_b
            and existing.get("chunk") == args.chunk
            and existing.get("progress_mib") == args.progress_mib
        )
        if ok:
            for key in ("a", "b"):
                p = out / existing["files"][key]["path"]
                info = existing["files"][key]
                if not p.exists() or p.stat().st_size != info["size"]:
                    ok = False
                    break
                h = hashlib.sha256()
                with p.open("rb") as f:
                    for block in iter(lambda: f.read(8 * 1024 * 1024), b""):
                        h.update(block)
                if h.hexdigest() != info["sha256"]:
                    ok = False
                    break
        if ok:
            print(f"reuse {manifest_path} (seeds={args.seed_a:#x}/{args.seed_b:#x} "
                  f"size_each={args.size_each} chunk={args.chunk})")
            return

    print(f"generating payload-a/b: size_each={args.size_each} "
          f"seed_a={args.seed_a:#x} seed_b={args.seed_b:#x} chunk={args.chunk}")
    files = {}
    for key, seed, name in (("a", args.seed_a, "payload-a.bin"),
                           ("b", args.seed_b, "payload-b.bin")):
        p = out / name
        info = generate_one(p, args.size_each, seed, args.chunk, args.progress_mib)
        if info["byte_values_present"] != 256:
            sys.exit(f"{name}: only {info['byte_values_present']} byte values")
        # Add the requested prefix SHAs from the 1 MiB progress map.
        progress = {int(k): v for k, v in info["progress_sha256"].items()}
        info["prefix_sha256"] = {
            str(s): progress.get(s // (1024 * 1024)) for s in sizes
        }
        files[key] = info
        print(f"  {name}: size={info['size']} sha256={info['sha256']} "
              f"progress_entries={len(info['progress_sha256'])}")

    manifest = {
        "format": "sstp-usernet-payload-manifest-v1",
        "generator": "gen_payload.py",
        "note": "Reproducible seeded payloads. Reuse these files/manifest; "
                "do not regenerate per test. Large binaries are gitignored.",
        "size_each": args.size_each,
        "seed_a": args.seed_a,
        "seed_b": args.seed_b,
        "chunk": args.chunk,
        "progress_mib": args.progress_mib,
        "sizes": sizes,
        "files": files,
    }
    tmp = manifest_path.with_suffix(".json.tmp")
    tmp.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
    tmp.replace(manifest_path)
    print(f"wrote {manifest_path}")


if __name__ == "__main__":
    main()