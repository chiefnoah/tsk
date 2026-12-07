"""Exercise a failed pre-hook, independent edit, and retry in a fresh repository."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time


def check(binary, linked):
    binary = str(Path(binary).resolve())
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        env = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "TSK_"))}
        env.update(HOME=tmp, GIT_CONFIG_NOSYSTEM="1", XDG_CONFIG_HOME=tmp)

        def run(*args, text=None):
            return subprocess.run(args, cwd=tmp, env=env, input=text, text=True,
                                  capture_output=True, check=True, timeout=15).stdout.strip()

        def refs():
            return dict(line.split() for line in run(
                "git", "for-each-ref", "--format=%(refname) %(objectname)",
                "refs/tsk/", "refs/tsk-local/").splitlines())

        run("git", "init", "-q")
        writer_b = root
        if linked:
            run("git", "-c", "user.name=Test", "-c", "user.email=t@invalid",
                "commit", "--allow-empty", "-qm", "fixture")
            writer_b = root / "linked"
            run("git", "worktree", "add", "--detach", "-q", writer_b)
        run(binary, "push", "Old target")
        run(binary, "push", "New target")
        run(binary, "push", "-b", "[[tsk-1]]", "--", "Source")
        pre = '''#!/bin/sh
set -eu
echo pre >> "$TSK_ROOT/trace"
if test ! -e "$TSK_ROOT/release"; then
    "$TSK_BIN" --no-hooks prop set -T "$TSK_TASK_ID" child retained
    echo child >> "$TSK_ROOT/trace"
    touch "$TSK_ROOT/ready"
    while test ! -e "$TSK_ROOT/release"; do sleep 0.02; done
    echo rejected >> "$TSK_ROOT/trace"
    exit 7
fi
'''
        post = '#!/bin/sh\necho post >> "$TSK_ROOT/trace"\n'
        for phase, script in [("pre", pre), ("post", post)]:
            run(binary, "hook", "create", phase + "/prop/stage", "-f", "-", text=script)

        def taskref(i):
            return "refs/tsk/tasks/" + run(binary, "show", "-t", str(i), "-i")

        old, new, source = map(taskref, (1, 2, 3))
        def moved(a, b):
            return {k for k in a.keys() | b.keys() if a.get(k) != b.get(k)}
        prop = "refs/tsk/properties/"
        args = [binary, "prop", "set", "-t", "3", "stage", "ready"]
        before = refs()
        proc = subprocess.Popen(args, cwd=tmp, env=env, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, text=True)
        try:
            until = time.monotonic() + 10
            while not (root / ".git/ready").exists():
                assert proc.poll() is None and time.monotonic() < until, "pre-hook did not pause"
                time.sleep(.01)
            child = refs()
            assert moved(before, child) == {source, prop + "child"}
            run(binary, "-C", writer_b, "--queue", "other", "--no-hooks", "edit",
                "-t", "3", "-b", "writer B [[tsk-2]]")
            saved = refs()
            assert moved(child, saved) == {old, new, source, prop + "references", prop + "referenced-by"}
            for name in (old, new, source):
                assert run("git", "rev-parse", saved[name] + "^") == child[name]
        finally:
            (root / ".git/release").touch()
            _, err = proc.communicate(timeout=15)
        failed = refs()
        run(*args)
        retry = refs()
        run(*args)
        repeated = refs()

        report = {"linked_worktree": linked, "exit": proc.returncode, "stderr": err.strip(),
                  "after_failure": sorted(moved(saved, failed)),
                  "retry": sorted(moved(failed, retry)), "repeat": sorted(moved(retry, repeated)),
                  "hooks": (root / ".git/trace").read_text().splitlines(),
                  "refs": {"before": before, "child": child, "writer_b": saved,
                           "failed": failed, "retry": retry, "repeated": repeated}}
        print(json.dumps(report, indent=2), flush=True)
        assert failed == saved, "rollback moved committed refs"
        assert proc.returncode == 2 and "conflict" in err.lower() and "exit 7" in err
        assert moved(failed, retry) == {source, prop + "stage"}
        assert run("git", "rev-parse", retry[source] + "^") == saved[source]
        assert repeated == retry
        assert run(binary, "prop", "get", "-t", "2", "referenced-by") == "[[tsk-3]]"
        assert run(binary, "prop", "get", "-t", "3", "references") == "[[tsk-2]]"
        assert run(binary, "prop", "get", "-t", "3", "child") == "retained"
        assert run(binary, "show", "-t", "3", "-R") == "Source\n\nwriter B [[tsk-2]]"
        for key, ref in [("references", source), ("referenced-by", new), ("stage", source)]:
            stable = ref.rsplit("/", 1)[1]
            assert run("git", "ls-tree", "--name-only", prop + key) == stable
            assert run("git", "rev-parse", f"{prop}{key}:{stable}") == run("git", "rev-parse", f"{ref}:{key}")
        assert report["hooks"] == ["pre", "child", "rejected", "pre", "post", "pre", "post"]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary")
    parser.add_argument("--linked", action="store_true", help="run writer B in a linked worktree")
    args = parser.parse_args()
    check(args.binary, args.linked)
