"""Compare three release binaries on identical no-op saves in disposable Git repositories."""

import argparse
import hashlib
import os
from pathlib import Path
import random
import statistics
import subprocess
import tempfile
import time


INDEX = "refs/tsk/properties/referenced-by"
BODY = "Controlled benchmark body."
ENV = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "TSK_"))}
ENV.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1", LC_ALL="C")


def run(repo, *args, data=None):
    return subprocess.run(args, cwd=repo, env=ENV, input=data, capture_output=True,
                          check=True, timeout=60).stdout


def fixture(repo, baseline, size):
    run(repo, "git", "init", "-q")
    run(repo, "git", "config", "user.name", "Benchmark")
    run(repo, "git", "config", "user.email", "benchmark@example.invalid")
    run(repo, "git", "config", "gc.auto", "0")
    run(repo, baseline, "--no-hooks", "push", "--", f"Benchmark source\n{BODY}")
    run(repo, baseline, "--no-hooks", "prop", "set", "-t", "1", "tag", "stable")

    # No synthetic row names the source. This measures discovery cost, not repair writes.
    entries = []
    for i in range(size):
        stable = hashlib.sha1(f"unrelated-{i}".encode()).hexdigest()
        value = f"[[other-{i + 1}]]".encode()
        encoded = f"size: {len(value)}\n".encode() + value + b"\n"
        oid = run(repo, "git", "hash-object", "-w", "--stdin", data=encoded).decode().strip()
        entries.append(f"100644 blob {oid}\t{stable}\n")
    if entries:
        tree = run(repo, "git", "mktree", data="".join(sorted(entries)).encode()).strip()
        commit = run(repo, "git", "commit-tree", tree, "-m", "Synthetic index").strip()
        run(repo, "git", "update-ref", INDEX, commit)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("baseline", "index", "pending"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--samples", type=int, default=41)
    parser.add_argument("--warmups", type=int, default=7)
    args = parser.parse_args()
    if args.samples < 2 or args.warmups < 1:
        parser.error("Use at least two samples and one warmup.")
    binaries = {name: getattr(args, name).resolve(strict=True) for name in ("baseline", "index", "pending")}
    rng = random.Random(165166)
    print("rows operation build median_ms p10_ms p90_ms")
    for size in (0, 256, 2048):
        with tempfile.TemporaryDirectory(prefix="tsk-noop-") as repo:
            fixture(repo, binaries["baseline"], size)
            refs = ("git", "for-each-ref", "--format=%(refname) %(objectname)")
            initial = run(repo, *refs)
            for op, command in [("set", ["prop", "set", "-t", "1", "tag", "stable"]),
                                ("edit", ["edit", "-t", "1", "-b", BODY])]:
                samples = {name: [] for name in binaries}
                order = list(binaries)
                for i in range(-args.warmups, args.samples):
                    rng.shuffle(order)
                    for name in order:
                        assert run(repo, *refs) == initial
                        start = time.perf_counter_ns()
                        run(repo, binaries[name], "--no-hooks", *command)
                        ms = (time.perf_counter_ns() - start) / 1_000_000
                        assert run(repo, *refs) == initial, f"{name} changed a ref"
                        if i >= 0:
                            samples[name].append(ms)
                for name, values in samples.items():
                    deciles = statistics.quantiles(values, n=10, method="inclusive")
                    print(size, op, name, *(f"{x:.3f}" for x in
                          (statistics.median(values), deciles[0], deciles[-1])), flush=True)


if __name__ == "__main__":
    main()
