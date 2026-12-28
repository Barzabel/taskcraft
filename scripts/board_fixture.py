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
def local_board(exe, root, *, discover_from=None, manager_config=None):
    data = root / ("projects" if discover_from is None else "data")
    assert data.is_dir()
    board = root / ("board" + Path(exe).suffix)
    shutil.copy2(exe, board)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = {key: os.environ[key] for key in ("SystemRoot", "SYSTEMROOT", "TEMP", "TMP") if key in os.environ}
    env.update(PATH=str(root), TASKCRAFT_LOCAL_DIR=str(root / "local"), TOKIO_WORKER_THREADS="2")
    args = [board]
    if discover_from is None:
        env["TASKCRAFT_DATA_DIR"] = str(data)
        args.extend(["--data-dir", data])
    elif not discover_from.resolve().is_relative_to(root.resolve()):
        raise ValueError("Outside the disposable fixture")
    args.extend(["ui", "--port", str(port)])
    if manager_config is not None:
        if not manager_config.resolve(strict=True).is_relative_to(root.resolve()):
            raise ValueError("Manager config outside the disposable fixture")
        args.extend(["--manager-config", manager_config])
    with subprocess.Popen(args, env=env,
                          cwd=discover_from or root, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as process:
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
