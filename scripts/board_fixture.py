"""Run a loopback board over a disposable team() fixture without inheriting provider credentials."""
import os
import shutil
import socket
import subprocess
import time
from contextlib import contextmanager
from http.client import HTTPConnection
from pathlib import Path

from probe_ui import set_allowlist


@contextmanager
def local_board(exe, root):
    data = root / "projects"
    assert data.is_dir()
    board = root / ("board" + Path(exe).suffix)
    shutil.copy2(exe, board)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = {key: os.environ[key] for key in ("SystemRoot", "SYSTEMROOT", "TEMP", "TMP") if key in os.environ}
    env.update(PATH=str(root), TASKCRAFT_LOCAL_DIR=str(root / "local"), TASKCRAFT_DATA_DIR=str(data))
    with subprocess.Popen([board, "--data-dir", data, "ui", "--port", str(port)], env=env,
                          cwd=root, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as process:
        try:
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline and process.poll() is None:
                conn = HTTPConnection("127.0.0.1", port, timeout=2)
                try:
                    conn.request("GET", "/api/projects")
                    if conn.getresponse().status == 200:
                        break
                except OSError:
                    time.sleep(.1)
                finally:
                    conn.close()
            else:
                raise AssertionError("Disposable board did not start")
            set_allowlist(port)
            yield port
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=10)
