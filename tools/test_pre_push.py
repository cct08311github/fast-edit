"""Exercise the hook offline, with a private directory and a synthetic checker."""
import hashlib, os, re, select, shutil, subprocess, sys, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHECK = b'import sys\nprint(sys.argv[1], sys.stdin.read().strip())\n'
# Source the hook with functions taking the place of git and curl. The real
# checker, repository metadata and network are never needed by these tests.
SHELL = r'''
git() {
    [ "$#" = 2 ] && [ "$1" = rev-parse ] && [ "$2" = --git-common-dir ] || exit 2
    printf '%s\n' "$CACHE"
}
curl() {
    printf 'called\n' > "$MARK"
    [ "$#" = 8 ] && [ "$1" = -fsSL ] && [ "$2" = --retry ] && [ "$3" = 2 ] &&
        [ "$4" = --max-time ] && [ "$5" = 60 ] && [ "$6" = -o ] && [ "$8" = "$URL" ] || return 2
    shift 5
    case "$2" in "$CACHE"/public-check-*.py.????????) ;; *) return 2 ;; esac
    printf '%s\n' "$2" > "$MARK"
    printf 'partial' > "$2"
    case "$MODE" in
        interrupted) return 1 ;;
        invalid) return 0 ;;
        paired) printf 'ready %s\n' "$2"; read -r reply ;;
        hit) return 2 ;;
    esac
    cat "$PAYLOAD" > "$2"
}
set -- github
. "$HOOK"
'''


@unittest.skipUnless(os.name == "posix" and shutil.which("sh") and shutil.which("python3"), "POSIX hook")
class Cache(unittest.TestCase):
    def setUp(self):
        work = ROOT / ".work"
        work.mkdir(exist_ok=True)
        scratch = tempfile.TemporaryDirectory(dir=work)
        self.addCleanup(scratch.cleanup)
        root = Path(scratch.name)
        cache = root / "shared cache"
        cache.mkdir()
        payload, hook = root / "payload", root / "hook"
        payload.write_bytes(CHECK)
        source = (ROOT / ".githooks/pre-push").read_text(encoding="utf-8")
        source, count = re.subn(r"(?m)^sha256=[a-f0-9]{64}$", "sha256=" + hashlib.sha256(CHECK).hexdigest(), source)
        self.assertEqual(count, 1)
        hook.write_text(source, encoding="utf-8")
        commit = re.search(r"(?m)^commit=([a-f0-9]{40})$", source)[1]
        self.check = cache / f"public-check-{commit}.py"
        self.mark = root / "called"
        self.env = dict(os.environ, CACHE=str(cache), PAYLOAD=str(payload), HOOK=str(hook), MARK=str(self.mark))
        self.env["URL"] = f"https://raw.githubusercontent.com/cct08311github/fast-common/{commit}/public-check/check.py"
        self.env.pop("FAST_PRIVATE_TERMS", None)
        self.env.pop("FAST_PRIVATE_TERMS_FILE", None)

    def test_uses_working_python_without_consuming_push_input(self):
        self.check.write_bytes(CHECK)
        root = self.check.parent.parent
        env = dict(self.env, MODE="hit", TEST_INTERPRETER=sys.executable,
                   PATH=str(root) + os.pathsep + os.environ["PATH"])
        script = SHELL.replace("set -- github", "set -- origin repo")
        for name in ("python3", "python"):
            exe = root / name
            exe.write_text("#!/bin/sh\ncat >/dev/null\nexit 1\n")
            exe.chmod(0o700)
        p = subprocess.run(["sh", "-c", script], env=env, input=b"refs\n",
                           capture_output=True, timeout=15)
        self.assertNotEqual(p.returncode, 0)
        self.assertIn(b"needs Python 3", p.stderr)
        (root / "python").write_text('#!/bin/sh\nexec "$TEST_INTERPRETER" "$@"\n')
        p = subprocess.run(["sh", "-c", script], env=env, input=b"refs\n",
                           capture_output=True, timeout=15, check=True)
        self.assertEqual(p.stdout, b"pre-push refs\n")
        self.assertNotIn(b"::warning::", p.stderr)

    def test_github_warns_for_missing_or_empty_terms_without_printing_them(self):
        self.check.write_bytes(CHECK)
        for terms, warn in ((None, True), ("", True), ("  \n # ExampleOnly\n", True),
                            (" # note\n ExampleOnly ", False)):
            with self.subTest(terms=terms):
                env = dict(self.env, MODE="hit")
                if terms is not None:
                    env["FAST_PRIVATE_TERMS"] = terms
                p = subprocess.run(["sh", "-c", SHELL], env=env, input=b"refs\n",
                                   capture_output=True, timeout=15, check=True)
                self.assertEqual(p.stdout, b"github refs\n")
                self.assertEqual(b"::warning::" in p.stderr, warn)
                self.assertNotIn(b"ExampleOnly", p.stderr)

    def test_failed_download_keeps_the_previous_file_and_leaves_no_partial(self):
        for mode in ("invalid", "interrupted"):
            with self.subTest(mode=mode):
                self.mark.unlink(missing_ok=True)
                self.check.write_bytes(b"old")
                p = subprocess.run(["sh", "-c", SHELL], env=dict(self.env, MODE=mode), capture_output=True, timeout=15)
                self.assertTrue(self.mark.is_file())
                self.assertNotEqual(p.returncode, 0)
                self.assertIn(b"cannot verify" if mode == "invalid" else b"cannot download", p.stderr)
                self.assertEqual(self.check.read_bytes(), b"old")
                self.assertEqual(list(self.check.parent.iterdir()), [self.check])

    def test_a_valid_download_replaces_a_stale_cache(self):
        self.check.write_bytes(b"old")
        p = subprocess.run(["sh", "-c", SHELL], env=dict(self.env, MODE="download"), input=b"refs\n",
                           capture_output=True, timeout=15, check=True)
        self.assertTrue(self.mark.is_file())
        self.assertEqual(p.stdout, b"github refs\n")
        self.assertEqual(self.check.read_bytes(), CHECK)
        self.assertEqual(list(self.check.parent.iterdir()), [self.check])

    def test_hit_keeps_arguments_and_stdin(self):
        self.check.write_bytes(CHECK)
        p = subprocess.run(["sh", "-c", SHELL], env=dict(self.env, MODE="hit"), input=b"refs\n",
                           capture_output=True, timeout=15, check=True)
        self.assertEqual(p.stdout, b"github refs\n")
        self.assertFalse(self.mark.exists())

    def test_concurrent_downloads_do_not_expose_a_partial_file(self):
        workers = []
        paths = set()
        try:
            for _ in range(2):
                p = subprocess.Popen(["sh", "-c", SHELL], env=dict(self.env, MODE="paired"),
                                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                workers.append(p)
                self.assertTrue(select.select([p.stdout], [], [], 15)[0], "download did not start")
                line = p.stdout.readline()
                self.assertTrue(line.startswith(b"ready "), line)
                target = Path(os.fsdecode(line[len(b"ready "):].rstrip(b"\n")))
                self.assertEqual(target.parent, self.check.parent)
                self.assertNotEqual(target, self.check)
                self.assertNotIn(target, paths)
                self.assertEqual(target.read_bytes(), b"partial")
                paths.add(target)
                self.assertFalse(self.check.exists())
            for p in workers:
                out, err = p.communicate(b"go\n", timeout=15)
                self.assertEqual(p.returncode, 0, err)
                self.assertEqual(out.strip(), b"github")
                self.assertEqual(self.check.read_bytes(), CHECK)
            self.assertEqual(list(self.check.parent.iterdir()), [self.check])
        finally:
            for p in workers:
                if p.poll() is None:
                    p.kill()
                p.communicate(timeout=15)


if __name__ == "__main__":
    unittest.main()
