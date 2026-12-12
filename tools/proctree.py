"""proctree — the one implementation of ending (and judging) a process tree.

Three tools used to carry their own copy of `end_tree`, and the copies drifted:
a delta review deleted the group poll from two of them and every selftest stayed
green, because only one copy had the probe. The probe now lives beside the one
implementation it tests (`tools/reload.py`'s selftest), and everything else
imports this.

Nothing else in this module knows about midori; it is process-group plumbing.
"""

from __future__ import annotations

import os
import signal
import subprocess
import sys
import time


def end_tree(process: subprocess.Popen, grace: float = 20.0) -> None:
    """Ends the process *and everything under it*, and waits until it is gone.

    The command these tools start is `xvfb-run`, which starts a shell, which
    starts the binary; and the binary's own threads and children write into the
    directory the next run deletes. `terminate()` reaches only the wrapper, so
    the binary kept running: four `midori run --watch` processes and a dozen
    `Xvfb` servers were still alive after their lanes said they had finished.
    Starting in a new session (`start_new_session=True`) and signalling the
    group is what actually ends it.

    The group is ended **by the poll**. An earlier version SIGKILLed the group
    once and then polled — which meant deleting the poll changed nothing (a
    delta review measured that mutation surviving the whole suite): the single
    KILL did all the work and the poll was dead weight. Now the KILL happens
    inside the loop, only while the kernel still reports group members — a group
    that TERM already emptied is never signalled again, and a member that
    ignored TERM is killed by the loop and then watched until the kernel says
    the group is empty. `pgid` is captured before the child can be reaped:
    afterwards there is no asking the kernel where its group went.
    """
    pgid = process.pid  # start_new_session=True made the child a group leader
    try:
        os.killpg(pgid, signal.SIGTERM)
    except (ProcessLookupError, PermissionError):
        process.terminate()
    try:
        process.wait(timeout=grace)
    except subprocess.TimeoutExpired:
        pass
    deadline = time.monotonic() + grace
    while time.monotonic() < deadline:
        try:
            os.killpg(pgid, 0)
        except (ProcessLookupError, PermissionError):
            return
        try:
            os.killpg(pgid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            return
        # Reap the direct child if it died: a zombie still counts as a group
        # member, and an unreaped wrapper would spin this poll to the deadline.
        # (Measured: 6.01 s of pure zombie-spin, the KILL having landed in
        # 50 ms.)
        try:
            process.wait(timeout=0.1)
        except subprocess.TimeoutExpired:
            pass
        time.sleep(0.05)
    # The deadline passed and the kernel still reports members. Said, not
    # silent — a lane that cannot end what it started must not look clean.
    try:
        os.killpg(pgid, 0)
    except (ProcessLookupError, PermissionError):
        return
    print(
        f"end_tree: process group {pgid} still had members after {grace} s of KILL",
        file=sys.stderr,
    )
