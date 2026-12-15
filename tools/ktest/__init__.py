"""kiln's test harness: drives kiln through glaze on a serial port.

    session   a running machine: wait on its output, type into it
    qemu      the QEMU command line and its monitor
    check     the assertion helper and TestFailure
    runner    State, and running and reporting a suite
    kiln      facts from the source tree (boot manifest, init's services)
    shell     glaze helpers shared across areas (ps, stats, handles...)
    images    the test disks
    screen    the framebuffer read back as text
    tests/    the tests, a module per area, and the QEMU suite's order

The entry points are tools/qemu_test.py, um_test.py, boot_test.py and
bochs.py.
"""
