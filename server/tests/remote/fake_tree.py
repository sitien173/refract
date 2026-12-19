"""A worker that starts a grandchild, reports both PIDs, prints a line per stream, then sleeps."""

import os
import subprocess
import sys
import time
from pathlib import Path

grandchild = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(120)"])
pidfile = Path(sys.argv[1])
partial = pidfile.with_suffix(".tmp")
partial.write_text(f"{os.getpid()} {grandchild.pid}")
partial.replace(pidfile)
print("out1", flush=True)
print("err1", file=sys.stderr, flush=True)
time.sleep(120)
