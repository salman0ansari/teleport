"""Linux: private test CA, isolated Chromium profile, loopback HTTPS only."""
import argparse
import contextlib
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import time
import urllib.parse
from playwright.sync_api import sync_playwright


def run(*args):
    subprocess.run(args, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def certs(root):
    """Do not install anything into the developer's real trust store."""
    ca = root / "ca.crt"
    ca_key = root / "ca.key"
    cert = root / "test.crt"
    key = root / "test.key"
    csr = root / "test.csr"
    ext = root / "test.ext"
    ext.write_text(
        "basicConstraints=critical,CA:FALSE\n"
        "extendedKeyUsage=serverAuth\n"
        "subjectAltName=IP:127.0.0.1\n"
    )
    run("openssl", "req", "-new", "-x509", "-nodes", "-days", "1", "-newkey",
        "rsa:2048", "-subj", "/CN=Teleport Ephemeral Test CA",
        "-addext", "basicConstraints=critical,CA:TRUE", "-keyout", ca_key, "-out", ca)
    run("openssl", "req", "-new", "-nodes", "-newkey", "rsa:2048",
        "-subj", "/CN=127.0.0.1", "-keyout", key, "-out", csr)
    run("openssl", "x509", "-req", "-in", csr, "-days", "1", "-CA", ca,
        "-CAkey", ca_key, "-CAcreateserial", "-extfile", ext, "-out", cert)
    for name in [".pki/nssdb", ".local/share/pki/nssdb"]:
        path = root / name
        path.mkdir(parents=True)
        db = "sql:" + str(path)
        run("certutil", "-N", "-d", db, "--empty-password")
        run("certutil", "-A", "-d", db, "-t", "C,,", "-n", "ephemeral", "-i", ca)
    return cert, key


@contextlib.contextmanager
def offer(binary, file, cert, key):
    secret_path = file.parent / secrets.token_hex(8)
    server = subprocess.Popen(
        [binary, file, "--host", "127.0.0.1", "--cert", cert, "--key", key,
         "--link-file", secret_path, "--expires", "60"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    try:
        for _ in range(100):
            if server.poll() is not None:
                raise RuntimeError("HTTPS server exited early")
            if secret_path.exists() and secret_path.read_bytes().endswith(b"\n"):
                break
            time.sleep(0.05)
        assert secret_path.stat().st_mode & 0o077 == 0
        link = secret_path.read_text().strip()
        assert link.startswith("https://127.0.0.1:")
        yield link
    finally:
        server.terminate()
        stdout, stderr = server.communicate(timeout=10)
        assert stdout == b"" and b"#v1." not in stderr


def file_guards(binary, source, cert, key):
    root = source.parent
    not_a_file = root / "link"
    not_a_file.symlink_to(source)
    oversized = root / "large"
    with oversized.open("wb") as file:
        file.truncate(64 * 1024 * 1024 + 1)
    existing = root / "existing"
    existing.write_bytes(b"keep me")
    fresh = root / "fresh"
    for selected, output in [
        (source, existing), (not_a_file, fresh), (root, fresh), (key, fresh), (oversized, fresh)
    ]:
        attempt = subprocess.run(
            [binary, selected, "--host", "127.0.0.1", "--cert", cert, "--key", key,
             "--link-file", output, "--expires", "1"],
            capture_output=True, timeout=5,
        )
        assert attempt.returncode != 0 and b"#v1." not in attempt.stderr
        assert existing.read_bytes() == b"keep me" and not fresh.exists()


def exercise(args):
    global stage
    with tempfile.TemporaryDirectory(prefix="teleport-browser-") as temp:
        root = Path(temp)
        source = root / "demo data.bin"
        expected = secrets.token_bytes(2**20 + 25)
        source.write_bytes(expected)
        stage = "provision isolated CA"
        cert, key = certs(root)
        stage = "file guards"
        file_guards(args.binary, source, cert, key)
        stage = "start isolated Chromium"
        with sync_playwright() as pw:
            env = {**os.environ, "HOME": temp, "XDG_CONFIG_HOME": str(root / ".config"),
                   "XDG_DATA_HOME": str(root / ".local/share"), "XDG_CACHE_HOME": str(root / ".cache")}
            browser = pw.chromium.launch(
                executable_path=args.chromium, env=env, headless=True,
                args=["--disable-background-networking", "--no-proxy-server"],
            )
            try:
                page = browser.new_page(accept_downloads=True, ignore_https_errors=False,
                                        viewport={"width": 390, "height": 844})
                page.set_default_timeout(8000)
                page.route("**/*", lambda route: route.continue_()
                           if route.request.url.startswith("https://127.0.0.1:") else route.abort())
                with offer(args.binary, source, cert, key) as link:
                    stage = "browser validates private CA and page"
                    page.goto(link)
                    assert "#" not in page.url
                    assert page.evaluate("window.isSecureContext && !!crypto.subtle")
                    assert page.locator("#name").inner_text() == source.name
                    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
                    if args.preview:
                        page.screenshot(path=args.preview, full_page=True)
                    stage = "verify bytes and save"
                    page.locator("#receive").click()
                    page.locator("#save").wait_for()
                    assert page.locator("#heading").inner_text() == "File verified"
                    with page.expect_download() as download:
                        page.locator("#save").click()
                    assert download.value.suggested_filename == source.name
                    actual = root / "downloaded.bin"
                    download.value.save_as(actual)
                    assert actual.read_bytes() == expected
                    stage = "same link cannot be replayed"
                    page.goto("about:blank")
                    page.goto(link)
                    page.locator("#receive").click()
                    page.get_by_text("Transfer unavailable", exact=True).wait_for()
                    assert page.locator("#save").is_hidden()
                with offer(args.binary, source, cert, key) as link:
                    stage = "bad digest prevents save"
                    fields = urllib.parse.urlsplit(link).fragment.split(".")
                    fields[2] = "0" * 64
                    page.goto(link.partition("#")[0] + "#" + ".".join(fields))
                    page.locator("#receive").click()
                    page.get_by_text("Verification failed", exact=True).wait_for()
                    assert page.locator("#save").is_hidden()
            finally:
                browser.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("--preview", help="Optional PNG screenshot of the synthetic fixture")
    parser.add_argument("--chromium", help="Chromium executable (default: Playwright's)")
    args = parser.parse_args()
    args.binary = args.binary.resolve()
    stage = "setup"
    try:
        exercise(args)
    except Exception as error:
        # Raw browser exceptions can include the private link.
        raise SystemExit(f"FAIL: {stage} ({type(error).__name__})") from None
    print("PASS: trusted HTTPS, verified binary download, single use, digest rejection")
