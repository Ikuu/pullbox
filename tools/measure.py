"""Compare revisions or the working tree with isolated fixture data and no network."""
import argparse
import io
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def measure(revision, avif):
    commit = revision if revision == "WORKTREE" else subprocess.check_output(
        ["git", "rev-parse", "--verify", "--end-of-options", revision + "^{commit}"],
        cwd=ROOT, text=True).strip()
    print(f"Measuring {commit[:10]}", flush=True)
    crate = f"bench-{commit[:10].lower()}"
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        inputs = ["src", "Cargo.toml", "Cargo.lock", "packaging"]
        if commit == "WORKTREE":
            for name in inputs:
                if (ROOT / name).is_dir():
                    shutil.copytree(ROOT / name, work / name)
                else:
                    shutil.copyfile(ROOT / name, work / name)
        else:
            archive = subprocess.check_output(["git", "archive", commit, *inputs], cwd=ROOT)
            with tarfile.open(fileobj=io.BytesIO(archive)) as files:
                files.extractall(work, filter="data")
        # Different crate names keep Cargo from reusing another checkout's test binary.
        for name in ["Cargo.toml", "Cargo.lock"]:
            path = work / name
            path.write_text(path.read_text().replace('name = "pullbox"', f'name = "{crate}"'))
        with (work / "Cargo.toml").open("a") as manifest:
            manifest.write(f'\n[profile.dev.package."{crate}"]\nopt-level = 2\n')
        # Expose internal helpers only in the disposable checkout.
        for rel, names in [("thumbnails", ["mod generate;"]),
                           ("convert", ["fn compress_avif_with(", "fn rewrite_cbz_with("])]:
            path = work / "src" / rel / "mod.rs"
            code = path.read_text()
            for name in names:
                code = code.replace(name, "pub(crate) " + name)
            path.write_text(code)
        app = work / "src/app.rs"
        harness = (ROOT / "tools/measure.rs").read_text()
        if not (work / "src/app/operations.rs").exists():
            harness = harness.replace("app.settings_writer.submit(&app.settings)", "app.settings.save()?")
            harness = harness.replace("app.apply_edits(changes)", "app.reload()")
        with app.open("a") as source:
            source.write("\n" + harness)
        env = dict(os.environ, CARGO_TARGET_DIR=str(ROOT / "target"),
                   XDG_CONFIG_HOME=str(work / "config"), XDG_CACHE_HOME=str(work / "cache"),
                   XDG_DATA_HOME=str(work / "data"), PULLBOX_DB=str(work / "library.db"))
        if avif:
            env["PULLBOX_MEASURE_AVIF"] = "1"
            if Path("/proc/self/stat").exists():
                env["PULLBOX_CLOCK_TICKS"] = str(os.sysconf("SC_CLK_TCK"))
        subprocess.run(["cargo", "test", "--locked", "--offline", "--quiet",
                        "app::measure_pullbox", "--", "--exact", "--nocapture"], cwd=work, env=env, check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--avif", action="store_true", help="only measure full-size AVIF conversions")
    parser.add_argument("refs", nargs="*", help="Git revisions or WORKTREE")
    args = parser.parse_args()
    defaults = ["HEAD", "WORKTREE"] if args.avif else ["8746d9e", "HEAD"]
    for ref in args.refs or defaults:
        measure(ref, args.avif)
