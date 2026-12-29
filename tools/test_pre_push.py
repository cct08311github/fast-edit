"""Exercise the hook offline, with a private directory and a synthetic checker."""
import hashlib, os, re, select, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHECK = b'import sys\nprint(sys.argv[1], sys.stdin.read().strip())\n'
# Source the hook with functions taking the place of git and curl. The real
# checker, repository metadata and network are never needed by these tests.
SHELL = r'''
git() { printf '%s\n' "$CACHE"; }
curl() {
    while [ "$1" != "-o" ]; do shift; done
    printf 'partial' > "$2"
    case "$MODE" in
        interrupted) return 1 ;;
        invalid) return 0 ;;
        paired) echo ready; read -r reply ;;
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
        self.env = dict(os.environ, CACHE=str(cache), PAYLOAD=str(payload), HOOK=str(hook))

    def test_failed_download_keeps_the_previous_file_and_leaves_no_partial(self):
        for mode in ("invalid", "interrupted"):
            with self.subTest(mode=mode):
                self.check.write_bytes(b"old")
                p = subprocess.run(["sh", "-c", SHELL], env=dict(self.env, MODE=mode), capture_output=True, timeout=15)
                self.assertNotEqual(p.returncode, 0)
                self.assertEqual(self.check.read_bytes(), b"old")
                self.assertEqual(list(self.check.parent.iterdir()), [self.check])

    def test_hit_keeps_arguments_and_stdin(self):
        self.check.write_bytes(CHECK)
        p = subprocess.run(["sh", "-c", SHELL], env=dict(self.env, MODE="hit"), input=b"refs\n",
                           capture_output=True, timeout=15, check=True)
        self.assertEqual(p.stdout, b"github refs\n")

    def test_concurrent_downloads_do_not_expose_a_partial_file(self):
        workers = []
        try:
            for _ in range(2):
                p = subprocess.Popen(["sh", "-c", SHELL], env=dict(self.env, MODE="paired"),
                                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                workers.append(p)
                self.assertTrue(select.select([p.stdout], [], [], 15)[0], "download did not start")
                self.assertEqual(p.stdout.readline(), b"ready\n")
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
