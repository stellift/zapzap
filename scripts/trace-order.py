import gdb, os, subprocess

binary = gdb.current_progspace().filename
names = {}
for line in subprocess.check_output(["nm", "--defined-only", binary], text=True).splitlines():
    address, kind, name = line.split(maxsplit=2)
    if kind in "tTwW" and not name.startswith((".", "__init", "_start")):
        names.setdefault(int(address, 16), []).append(name)
for setting in ("pagination off", "confirm off", "print thread-events off"):
    gdb.execute("set " + setting)
for address in names:
    gdb.Breakpoint("*%#x" % address, temporary=True, internal=True)
gdb.execute("run %s >/dev/null 2>&1" % os.environ.get("TRACE_ARGS", ""))
with open(os.environ["TRACE_ORDER"], "a") as order:
    while gdb.selected_inferior().pid:
        pc = int(gdb.parse_and_eval("$pc"))
        if pc not in names:
            break
        order.writelines(name + "\n" for name in names[pc])
        gdb.execute("continue")
