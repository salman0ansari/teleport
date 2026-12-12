"""Local, isolated Teleport CLI smoke test; only generates throwaway files."""
import os
import selectors
import subprocess
import sys
import tempfile
from pathlib import Path


def cli(binary, env, *args, **kwargs):
    return subprocess.run(
        [binary, *args], env=env, capture_output=True, timeout=40, **kwargs
    )


def transfer(binary, env, path, receiver, *send_args):
    sender = subprocess.Popen(
        [binary, "send", str(path), "--local", "--expires", "90s", *send_args],
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    try:
        with selectors.DefaultSelector() as s:
            s.register(sender.stdout, selectors.EVENT_READ)
            if not s.select(15):
                raise RuntimeError("sender did not produce a ticket")
            ticket = sender.stdout.readline().decode().strip()
        if not ticket:
            raise RuntimeError(sender.stderr.readline().decode())
        receiver(ticket)
    finally:
        sender.terminate()
        try:
            sender.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            sender.kill()
            sender.communicate()


def run(binary):
    with tempfile.TemporaryDirectory(prefix="teleport-smoke-") as d:
        root = Path(d)
        env = dict(os.environ, TELEPORT_STATE_DIR=str(root / "state"))
        source = root / "source"
        source.mkdir()
        (source / "inner").mkdir()
        wanted = os.urandom(3 * 2**20 + 123)
        (source / "inner" / "data.bin").write_bytes(wanted)
        (source / "empty.txt").write_text("")
        dest = root / "dest"
        dest.mkdir()

        def receive_tree(ticket):
            result = cli(binary, env, "get", ticket, "--output", str(dest), "--local")
            assert result.returncode == 0, result.stderr.decode()
            assert (dest / "source" / "inner" / "data.bin").read_bytes() == wanted
            assert (dest / "source" / "empty.txt").is_file()
            again = cli(binary, env, "get", ticket, "--output", str(dest), "--local")
            assert again.returncode != 0, "an existing destination was accepted"
            assert (dest / "source" / "inner" / "data.bin").read_bytes() == wanted

        transfer(binary, env, source, receive_tree)
        history = cli(binary, env, "history")
        assert history.returncode == 0 and b"receiv" in history.stdout.lower(), history.stderr

        def stream(ticket):
            result = cli(binary, env, "get", ticket, "--stdout", "--local")
            assert result.returncode == 0, result.stderr.decode()
            assert result.stdout == wanted, "binary stdout changed or included status"
        transfer(binary, env, source / "inner" / "data.bin", stream)
    print("PASS encrypted local folder transfer, integrity, no clobber, history, and binary stdout")


if __name__ == "__main__":
    run(str(Path(sys.argv[1]).resolve()))
