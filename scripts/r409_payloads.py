"""Generate isolated deterministic loopback fixtures. Never overwrite a payload directory."""
import argparse
import hashlib
import json
from pathlib import Path


def create(root, mib=2048):
    root.mkdir(parents=True, exist_ok=False)
    files = {}
    for key in "ab":
        path = root / f"payload-{key}.bin"
        digest = hashlib.sha256()
        progress, prefixes = {}, {}
        with path.open("xb") as out:
            for i in range(1, mib+1):
                chunk = hashlib.shake_256(f"R409-{key}-{i}".encode()).digest(1 << 20)
                out.write(chunk)
                digest.update(chunk)
                progress[str(i)] = digest.hexdigest()
                if i in (64, 1024, 2048, mib):
                    prefixes[str(i << 20)] = digest.hexdigest()
        files[key] = dict(path=path.name, size=path.stat().st_size, prefix_sha256=prefixes,
                          progress_sha256=progress, sha256=digest.hexdigest())
    (root/"payload-manifest.json").write_text(json.dumps(dict(files=files), indent=2)+"\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    create(parser.parse_args().output)
