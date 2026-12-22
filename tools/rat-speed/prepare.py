"""Materialize the optional RDNA1 renderer in target/, keeping the normal build intact."""
import argparse
from pathlib import Path
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
REF = "2d0f5907cdf52a08c047a23086387227fb162093"
SHADOW = "shaders/replace/191ecaed66eea3b1.compute.hlsl"


def prepare(source: Path, name: str) -> Path:
    if not name.isascii() or not name.replace("-", "").isalnum():
        raise ValueError("Expected a short output name under target/")
    target = ROOT / "target"
    target.mkdir(exist_ok=True)
    dest = target / name
    if dest.exists():
        raise FileExistsError(f"Choose an unused build directory: {dest}")

    def git(*args):
        return subprocess.check_output(["git", "-C", str(source), *args])

    git("cat-file", "-e", REF + "^{commit}")
    with tempfile.TemporaryDirectory(dir=target) as tmp:
        work = Path(tmp)
        for folder in [".cargo", "apps", "crates", "shaders", "locales"]:
            shutil.copytree(ROOT / folder, work / folder)
        for f in ["Cargo.lock", "Cargo.toml", "rust-toolchain.toml", "VERSION",
                  "README.md", "CHANGELOG.md", "LICENSE", "NOTICE", ".larp-root"]:
            shutil.copy2(ROOT / f, work / f)
        # Only the staging tree drops the old hand-written shadow pass.
        (work / SHADOW).unlink(missing_ok=True)
        for row in (HERE / "sources.txt").read_text().splitlines():
            src, out = row.split()
            path = work / out
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(git("show", f"{REF}:{src}").replace(b"\r\n", b"\n"))
        for name in ["ambient.rs", "pipeline/make.rs"]:
            path = work / "crates/larp-gpu/src" / name
            path.write_bytes(path.read_bytes().replace(b"\r\n", b"\n"))
        # Resolve patch paths explicitly against the staging directory.
        subprocess.run(["git", "apply", "--whitespace=nowarn",
                        "--directory=" + work.relative_to(ROOT).as_posix(),
                        str(HERE / "lighting-and-preload.patch")], cwd=ROOT, check=True)
        if "mod ambient_probes;" not in (work / "crates/larp-gpu/src/lib.rs").read_text():
            raise RuntimeError("Renderer patch missing")
        work.rename(dest)
    return dest


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=Path(r"E:\LumeGX-RDNA1"))
    parser.add_argument("--name", default="rat-speed")
    args = parser.parse_args()
    print(prepare(args.source, args.name))

