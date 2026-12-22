"""What one synced journal write costs on the disk under DIR (docs/DURABILITY.md, "The cost").

    python3 test/fsync_time.py DIR [COUNT]

Appends COUNT (default 200) records of 160 bytes to a file `fsync_time.tmp` in DIR, each with one
`os.write` followed by `os.fdatasync`, exactly the two system calls `Journal::append` makes for one
registration (src/journal.rs). Each pair is timed with `time.perf_counter_ns`. Then the same COUNT
appends without `fdatasync`, to show what the disk adds. The file is removed at the end, also
after Ctrl+C. Standard library only.

This is the latency of one write, not a throughput benchmark: the disk, not our code, decides it,
and it takes well under ten seconds. Still, run it while nothing else writes to the same disk.
"""
import os
import sys
import time

RECORD = b"x" * 159 + b"\n"  # 160 bytes, about one registration record


def file_system(path):
    """The type of the file system that holds `path`: the longest matching mount point."""
    path = os.path.realpath(path)
    best, kind, source = "", "?", "?"
    with open("/proc/mounts") as f:
        for line in f:
            dev, point, fs = line.split()[:3]
            point = point.replace("\\040", " ")
            inside = path == point or path.startswith(point.rstrip("/") + "/")
            if inside and len(point) > len(best):
                best, kind, source = point, fs, dev
    return kind, source, best


def times(fd, count, sync):
    out = []
    for _ in range(count):
        start = time.perf_counter_ns()
        os.write(fd, RECORD)
        if sync:
            os.fdatasync(fd)
        out.append(time.perf_counter_ns() - start)
    return sorted(out)


def report(name, ns):
    ms = [t / 1e6 for t in ns]
    median = ms[len(ms) // 2]
    p99 = ms[min(len(ms) - 1, (len(ms) * 99) // 100)]
    print(f"{name:<22} min {ms[0]:.3f}  median {median:.3f}  p99 {p99:.3f}  max {ms[-1]:.3f} ms"
          f"  (total for 90 registrations: {90 * median:.3f} ms)")


def main():
    if len(sys.argv) not in (2, 3):
        sys.exit(__doc__.split("\n\n")[1])
    folder = sys.argv[1]
    count = int(sys.argv[2]) if len(sys.argv) == 3 else 200
    kind, source, point = file_system(folder)
    print(f"{folder}: {kind} on {source} (mounted at {point}), {count} records of {len(RECORD)} bytes")
    if kind in ("tmpfs", "ramfs"):
        print(f"{folder} is on {kind}: fsync does nothing here. "
              "Point this script at the folder where the real journal lives.")
    path = os.path.join(folder, "fsync_time.tmp")
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_APPEND | os.O_EXCL, 0o600)
    try:
        report("write + fdatasync", times(fd, count, True))
        report("write only", times(fd, count, False))
    finally:
        os.close(fd)
        os.remove(path)


if __name__ == "__main__":
    main()
