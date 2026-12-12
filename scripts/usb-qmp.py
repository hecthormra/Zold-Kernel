#!/usr/bin/env python3
"""Drive QEMU input events over QMP and verify the UHCI/HID path.

The kernel is booted with a real USB keyboard and mouse attached directly to
root ports 1 and 2 (no hub).  This script:

  * waits for the interactive shell on the serial log,
  * types a first `usbinfo` through QEMU's input layer (which reaches the USB
    HID keyboard), recording the baseline counters,
  * injects relative mouse movement,
  * types a second `usbinfo`,
  * asserts that USB keyboard reports, decoded keys and mouse reports all
    advanced, proving the injected events travelled through UHCI endpoints
    rather than the legacy PS/2 controller.

Events are sent without a `device` filter because QEMU's QOM device naming
for HID devices differs across versions; in practice the attached USB HID
handlers receive them and the counters above distinguish USB from PS/2.
"""

import json
import os
import re
import socket
import sys
import time

QCODE_RETURN = "ret"


class Qmp:
    def __init__(self, path, timeout=20.0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            if os.path.exists(path):
                break
            time.sleep(0.05)
        else:
            raise RuntimeError(f"QMP socket {path} did not appear")
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.connect(path)
        self.file = self.sock.makefile("rwb")
        self.command({"execute": "qmp_capabilities"})

    def command(self, payload):
        self.file.write((json.dumps(payload) + "\n").encode())
        self.file.flush()
        while True:
            line = self.file.readline()
            if not line:
                raise RuntimeError("QMP connection closed")
            message = json.loads(line)
            if "return" in message or "error" in message:
                return message

    def send_key(self, qcode):
        events = [
            {"type": "key", "data": {"down": True, "key": {"type": "qcode", "data": qcode}}},
            {"type": "key", "data": {"down": False, "key": {"type": "qcode", "data": qcode}}},
        ]
        result = self.command({"execute": "input-send-event", "arguments": {"events": events}})
        if "error" in result:
            raise RuntimeError(f"input-send-event failed: {result['error']}")

    def send_text(self, text):
        for character in text:
            self.send_key(character)
            time.sleep(0.06)

    def send_mouse(self, dx, dy):
        events = [
            {"type": "rel", "data": {"axis": "x", "value": dx}},
            {"type": "rel", "data": {"axis": "y", "value": dy}},
        ]
        result = self.command({"execute": "input-send-event", "arguments": {"events": events}})
        if "error" in result:
            raise RuntimeError(f"input-send-event (mouse) failed: {result['error']}")


def read_log(path):
    try:
        with open(path, "r", errors="replace") as handle:
            return handle.read()
    except FileNotFoundError:
        return ""


def wait_for(log_path, marker, timeout):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if marker in read_log(log_path):
            return True
        time.sleep(0.1)
    return False


def last_match(pattern, text):
    matches = list(re.finditer(pattern, text))
    return matches[-1] if matches else None


def main():
    if len(sys.argv) != 4:
        print("usage: usb-qmp.py <serial-log> <qmp-socket> <boot-timeout>", file=sys.stderr)
        return 2
    log_path, qmp_path, boot_timeout = sys.argv[1], sys.argv[2], float(sys.argv[3])

    if not wait_for(log_path, "Interactive shell ready", boot_timeout):
        print("usb-smoke: shell did not become ready", file=sys.stderr)
        return 1

    ready = last_match(r"\[usb\] ready: (\d+) root port\(s\), (\d+) keyboard\(s\), (\d+) mouse\(s\)", read_log(log_path))
    if not ready or ready.group(2) != "1" or ready.group(3) != "1":
        print("usb-smoke: expected one USB keyboard and one USB mouse", file=sys.stderr)
        return 1

    qmp = Qmp(qmp_path)

    # Baseline statistics, typed through the HID path.
    qmp.send_text("usbinfo")
    qmp.send_key(QCODE_RETURN)
    time.sleep(1.5)

    log = read_log(log_path)
    baseline_keyboard = last_match(
        r"usb: keyboard addr=\d+ ep=0x[0-9a-f]+ maxp=\d+ keys=(\d+) reports=(\d+)", log
    )
    baseline_mouse = last_match(r"usb: mouse addr=\d+ ep=0x[0-9a-f]+ maxp=\d+ moves=(\d+)", log)
    if not baseline_keyboard or not baseline_mouse:
        print("usb-smoke: baseline usbinfo output missing", file=sys.stderr)
        print(log[-2000:], file=sys.stderr)
        return 1
    base_keys = int(baseline_keyboard.group(1))
    base_reports = int(baseline_keyboard.group(2))
    base_moves = int(baseline_mouse.group(1))

    # Real relative motion through the USB mouse endpoint.
    for _ in range(4):
        qmp.send_mouse(64, 32)
        time.sleep(0.15)
    time.sleep(0.5)

    # A second usbinfo proves the injected keystrokes reached the shell.
    qmp.send_text("usbinfo")
    qmp.send_key(QCODE_RETURN)
    time.sleep(1.5)

    log = read_log(log_path)
    final_keyboard = last_match(
        r"usb: keyboard addr=\d+ ep=0x[0-9a-f]+ maxp=\d+ keys=(\d+) reports=(\d+)", log
    )
    final_mouse = last_match(r"usb: mouse addr=\d+ ep=0x[0-9a-f]+ maxp=\d+ moves=(\d+)", log)
    if not final_keyboard or not final_mouse:
        print("usb-smoke: final usbinfo output missing", file=sys.stderr)
        print(log[-2000:], file=sys.stderr)
        return 1
    keys = int(final_keyboard.group(1))
    reports = int(final_keyboard.group(2))
    moves = int(final_mouse.group(1))

    failures = []
    if keys <= base_keys:
        failures.append(f"decoded keys did not advance ({base_keys} -> {keys})")
    if reports <= base_reports:
        failures.append(f"keyboard reports did not advance ({base_reports} -> {reports})")
    if moves <= base_moves:
        failures.append(f"mouse reports did not advance ({base_moves} -> {moves})")
    if log.count("usb: uhci io=") < 2:
        failures.append("second usbinfo command was not executed")
    if "[usb] key 'u' (usage 0x18)" not in log:
        failures.append("HID usage map did not decode the injected 'u'")

    if failures:
        print("usb-smoke: FAIL", file=sys.stderr)
        for failure in failures:
            print(f"  - {failure}", file=sys.stderr)
        print(log[-3000:], file=sys.stderr)
        return 1

    print(
        f"usb-smoke: PASS (keys {base_keys}->{keys}, keyboard reports {base_reports}->{reports}, mouse reports {base_moves}->{moves})"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
