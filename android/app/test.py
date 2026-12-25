#!/usr/bin/env python3
"""Uses the app on the emulator that is connected, like its user would, together with the program
on this computer. It changes how the emulator works, so it isn't for a real phone.

Usage: android/app/test.py APP.apk SAYW PICTURES
"""

import base64
import codecs
import fcntl
import http.client
import os
import pty
import re
import select
import shlex
import struct
import subprocess
import sys
import tempfile
import termios
import time
import zlib
from pathlib import Path
from xml.etree import ElementTree

PACKAGE = "io.github.rellebruhh.sayw"
HOME = "<!doctype html><title>Home</title><link rel=stylesheet href=css/style.css><h1>{}</h1>"
# Whoever opens the website must never see the last ones.
FILES = {
    "index.html": HOME.format("Hello from a phone"),
    "css/style.css": "h1 { color: teal }",
    ".env": "PASSWORD=secret",
    ".git/config": "[core]",
    "id_rsa": "secret",
}


class Problem(Exception):
    pass


def until(what, seconds, problem):
    """Waits until this returns something, and returns that."""
    end = time.monotonic() + seconds
    while True:
        found = what()
        if found:
            return found
        if time.monotonic() > end:
            raise Problem(problem)
        time.sleep(0.5)


class Phone:
    def __init__(self, pictures):
        self.pictures = pictures
        self.number = 0
        self.version = int(self.shell("getprop ro.build.version.sdk"))

    def adb(self, *arguments, seconds=180):
        run = subprocess.run(["adb", *arguments], capture_output=True, timeout=seconds)
        if run.returncode:
            raise Problem(f"adb {' '.join(arguments)}: {run.stdout + run.stderr}")
        return run.stdout

    def shell(self, command):
        return self.adb("shell", command).decode(errors="replace").strip()

    def as_root(self, command):
        return self.shell(f"su 0 sh -c {shlex.quote(command)}")

    def picture(self, name):
        self.number += 1
        file = self.pictures / f"{self.number:02}-{name}.png"
        file.write_bytes(self.adb("exec-out", "screencap", "-p"))

    def wait_for_others(self, nodes):
        """A slow emulator asks whether to close its own apps. Returns whether it did."""
        texts = [node.get("text") for node in nodes]
        late = next((text for text in texts if text.endswith("isn't responding")), None)
        if not late:
            return False
        if late.startswith("ServerAnythingYouWant"):
            raise Problem(late)
        print(f"  ({late})", flush=True)
        self.tap_at(nodes[texts.index("Wait")])
        return True

    def nodes(self):
        """Everything that is on the screen, as a screen reader would find it."""
        for _ in range(20):
            try:
                text = self.adb("exec-out", "uiautomator", "dump", "/dev/tty").decode(errors="replace")
            except Problem:
                text = ""
            page = re.search(r"<hierarchy.*</hierarchy>", text, re.DOTALL)
            if page:
                nodes = [node.attrib for node in ElementTree.fromstring(page[0]).iter("node")]
                if not self.wait_for_others(nodes):
                    return nodes
            # It wants the screen to stand still for a moment.
            time.sleep(0.3)
        raise Problem("the screen can't be read")

    def find(self, *texts, name=None, is_part=False):
        """Something with one of these texts, or with this name in the layout. Returns what
        Android says about it."""
        wanted = [text.casefold() for text in texts]
        for node in self.nodes():
            if name and node.get("resource-id") == f"{PACKAGE}:id/{name}":
                return node
            for text in (node.get("text"), node.get("content-desc")):
                text = text.casefold()
                if text in wanted or is_part and any(part in text for part in wanted):
                    return node
        return None

    def wait(self, *texts, seconds=40, **how):
        try:
            return until(lambda: self.find(*texts, **how), seconds, "")
        except Problem:
            self.picture("problem")
            words = [node.get("text") for node in self.nodes() if node.get("text")]
            raise Problem(f"{texts or how} isn't there, only {words}") from None

    def gone(self, *texts, seconds=40, **how):
        until(lambda: self.find(*texts, **how) is None, seconds, f"{texts or how} is still there")

    def tap(self, *texts, **how):
        def ready():
            node = self.wait(*texts, **how)
            return node if node.get("enabled") == "true" else None

        self.tap_at(until(ready, 40, f"{texts or how} can't be tapped"))

    def tap_at(self, node):
        left, top, right, bottom = map(int, re.findall(r"\d+", node.get("bounds")))
        self.shell(f"input tap {(left + right) // 2} {(top + bottom) // 2}")

    def last(self, text):
        """The last thing with this text, such as a button of a question."""
        return [node for node in self.nodes() if node.get("text").casefold() == text.casefold()][-1]

    def type(self, text, **where):
        self.tap(**where)
        self.shell(f"input text {shlex.quote(text)}")
        self.close_keyboard()

    def close_keyboard(self):
        if "mInputShown=true" in self.shell("dumpsys input_method"):
            self.back()

    def back(self):
        self.shell("input keyevent KEYCODE_BACK")

    def text(self, name):
        return self.wait(name=name).get("text")

    def open(self):
        self.shell(f"am start -W -n {PACKAGE}/.HomeScreen")

    def process(self):
        return self.shell(f"pidof {PACKAGE} || true")

    def restart(self):
        self.adb("reboot")
        time.sleep(5)

        def is_up():
            # Until then, the connection breaks off now and then.
            try:
                return self.shell("getprop sys.boot_completed") == "1"
            except Problem:
                return False

        until(is_up, 240, "the phone doesn't start")


class Terminal:
    """A command that somebody uses in a large terminal on this computer."""

    def __init__(self, *command):
        self.screen, inside = pty.openpty()
        fcntl.ioctl(inside, termios.TIOCSWINSZ, struct.pack("HHHH", 60, 120, 0, 0))
        self.process = subprocess.Popen(
            command, stdin=inside, stdout=inside, stderr=inside, start_new_session=True,
        )
        os.close(inside)
        # A character can arrive in two parts.
        self.decoder = codecs.getincrementaldecoder("utf-8")()
        self.said = ""

    def wait(self, pattern, seconds=60):
        """Waits until it has said this. Returns the match."""
        end = time.monotonic() + seconds
        while not (found := re.search(pattern, self.said, re.DOTALL)):
            if time.monotonic() > end or not self.listen():
                raise Problem(f"{pattern} isn't in: {self.said}")
        return found

    def listen(self):
        """Returns whether it may say more."""
        if select.select([self.screen], [], [], 1)[0]:
            try:
                self.said += self.decoder.decode(os.read(self.screen, 65536))
            except OSError:
                # It has ended.
                return False
        return True

    def type(self, line):
        os.write(self.screen, f"{line}\n".encode())

    def end(self):
        while self.process.poll() is None and self.listen():
            pass
        return self.process.wait(timeout=60)


def draw(said, file):
    """Makes a picture of the code that `sayw pair` has drawn."""
    lines = re.findall(r"\x1b\[38;5;16;48;5;231m([ ▀▄█]+)\x1b\[0m", said)
    rows = [[point in shapes for point in line] for line in lines for shapes in ("▀█", "▄█")]
    check(len(rows) in (len(rows[0]), len(rows[0]) + 1), f"{len(rows)} rows of {len(rows[0])}")
    size = 16
    pixels = b"".join(
        (b"\0" + b"".join((b"\0" if is_dark else b"\xff") * 3 * size for is_dark in row)) * size
        for row in rows
    )

    def part(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    header = struct.pack(">IIBBBBB", len(rows[0]) * size, len(rows) * size, 8, 2, 0, 0, 0)
    parts = part(b"IHDR", header) + part(b"IDAT", zlib.compress(pixels)) + part(b"IEND", b"")
    file.write_bytes(b"\x89PNG\r\n\x1a\n" + parts)


class Computer:
    def __init__(self, program):
        self.program = str(program.resolve())

    def sayw(self, *arguments):
        run = subprocess.run([self.program, *arguments], capture_output=True, text=True, timeout=180)
        if run.returncode:
            raise Problem(f"sayw {' '.join(arguments)}: {run.stdout + run.stderr}")
        return run.stdout

    def address(self, server):
        """Where this computer opens a server of the phone, or None if it isn't running."""
        found = re.search(rf"http://(\S+--{server}\.localhost:\d+)", self.sayw("devices"))
        return found and found[1]


def get(address, path="/"):
    host, port = address.split(":")
    connection = http.client.HTTPConnection("127.0.0.1", int(port), timeout=30)
    connection.request("GET", path, headers={"Host": address})
    reply = connection.getresponse()
    return reply.status, reply.read().decode(errors="replace")


def is_there(address, words="Hello from a phone"):
    try:
        status, page = get(address)
        return status == 200 and words in page
    except OSError:
        return False


def check(is_so, problem):
    if not is_so:
        raise Problem(problem)


STEPS = []


def step(function):
    STEPS.append(function)
    return function


@step
def deploys_a_directory(test):
    """Only what may be published is copied."""
    phone = test.phone
    phone.open()
    phone.wait("Ready")
    phone.wait("No servers yet", is_part=True)
    phone.picture("empty")
    phone.tap("New server")
    phone.wait("New static site")
    phone.tap("Select directory")
    phone.tap("my-site")
    phone.tap("Use this folder", "Select", "Allow access to", is_part=phone.version == 29)
    if phone.version >= 30:
        phone.tap("Allow")
    phone.wait("my-site · 2 files", is_part=True)
    phone.wait("3 hidden or private items are excluded.", is_part=True)
    check(phone.text("name") == "my-site", "the name isn't suggested")
    phone.picture("new-server")
    phone.tap("Deploy")
    phone.wait("MB used", is_part=True)
    phone.wait("my-site")
    phone.picture("running")


@step
def asks_for_what_android_restricts(test):
    phone = test.phone
    phone.tap("Allow background use")
    phone.tap("Allow", "Yes")
    phone.gone("Background use is restricted")
    if phone.version >= 33:
        phone.tap("Allow notifications")
        phone.tap("Allow")
    phone.gone("Notifications are off")
    allowed = phone.shell("dumpsys deviceidle whitelist")
    check(PACKAGE in allowed, "it isn't exempt from battery optimization")


@step
def pairs_with_a_computer(test):
    phone, computer = test.phone, test.computer
    phone.tap("Pair device")
    pairing = Terminal(computer.program, "pair")
    code = pairing.wait(r"sayw pair (sayw1\w+)")[1]
    phone.wait("Scan code")
    phone.type(code, name="code")
    phone.picture("code")
    phone.tap("Pair")
    number = phone.text("number")
    phone.picture("number")
    pairing.wait("Type the number")
    pairing.type(number)
    phone.tap("Pair")
    phone.wait("Paired with", is_part=True)
    phone.picture("paired")
    phone.tap("Allow")
    check(pairing.end() == 0, f"the computer says: {pairing.said}")
    phone.wait("Connected · can manage")
    phone.picture("connected")
    test.address = until(lambda: computer.address("my-site"), 30, "the computer sees no server")


@step
def shows_the_website_to_the_computer(test):
    until(lambda: is_there(test.address), 30, "the website isn't there")
    check(get(test.address, "/css/style.css")[0] == 200, "a part of it is missing")
    for path in ("/.env", "/.git/config", "/id_rsa"):
        check(get(test.address, path)[0] == 404, f"{path} is published")


@step
def says_so_in_a_notification(test):
    phone = test.phone
    phone.shell("cmd statusbar expand-notifications")
    phone.wait("1 server running")
    phone.picture("notification")
    phone.shell("cmd statusbar collapse")
    phone.wait("New server")


@step
def keeps_to_itself(test):
    """Neither other apps, nor a computer on a cable, nor a backup get anything from it."""
    phone = test.phone
    about = phone.shell(f"dumpsys package {PACKAGE}")
    flags = re.search(r"^ *(?:pkgF|f)lags=\[(.*)\]", about, re.MULTILINE)[1].split()
    check("HAS_CODE" in flags, f"the flags are {flags}")
    check(not {"DEBUGGABLE", "ALLOW_BACKUP"} & set(flags), f"the flags are {flags}")
    user = phone.shell(f"dumpsys package {PACKAGE} | grep -m1 -oE '(userId|appId)=[0-9]+'")
    user = user.partition("=")[2]
    # In these lists, 0A means that a program listens there.
    lists = phone.as_root("cat /proc/net/tcp /proc/net/tcp6").splitlines()
    open_ports = [line for line in lists if line.split()[3:4] == ["0A"] and line.split()[7] == user]
    check(user and not open_ports, f"user {user} listens at {open_ports}")
    check("sayw:servers" in phone.shell("dumpsys power"), "the phone may fall asleep")


@step
def obeys_the_computer(test):
    phone, computer = test.phone, test.computer
    name = test.address.partition("--")[0]
    with tempfile.TemporaryDirectory() as folder:
        Path(folder, "index.html").write_text(HOME.format("Second"))
        computer.sayw("run", "second", folder, "--ram", "128MB", "--on", name)
    phone.wait("second")
    second = until(lambda: computer.address("second"), 30, "the second one isn't there")
    until(lambda: is_there(second, "Second"), 30, "the second one doesn't answer")
    check("running" in computer.sayw("list", "--on", name), "the list is wrong")
    computer.sayw("stop", "second", "--on", name)
    phone.wait("Stopped · 128 MB limit")
    phone.picture("two-servers")
    phone.tap("second")
    phone.wait("Memory limit")
    phone.picture("stopped-server")
    phone.tap("Start")
    phone.tap("Stop")
    phone.wait("Stopped · 128 MB limit")


@step
def deletes_only_after_the_name_is_typed(test):
    phone = test.phone
    phone.tap("Remove")
    phone.wait("Enter the server name to confirm", is_part=True)
    check(phone.last("Remove").get("enabled") == "false", "it can be deleted at once")
    phone.type("second", name="name")
    phone.picture("remove")
    phone.tap_at(phone.last("Remove"))
    phone.wait("New server")
    phone.gone("second")


@step
def replaces_files(test):
    phone = test.phone
    test.put_website("Hello from a phone, again")
    phone.tap("my-site")
    phone.tap("Replace files")
    phone.tap("Select directory")
    phone.tap("my-site")
    phone.tap("Use this folder", "Select", "Allow access to", is_part=phone.version == 29)
    if phone.version >= 30:
        phone.tap("Allow")
    phone.wait("my-site · 2 files", is_part=True)
    phone.tap("Deploy")
    phone.wait("Status")
    until(lambda: is_there(test.address, "again"), 30, "the old files are still there")
    phone.back()


@step
def protects_the_battery(test):
    phone = test.phone
    phone.wait("New server")
    for reason, words in [
        ("set temp 460", "The battery is too hot."),
        ("unplug; dumpsys battery set level 10", "The battery is low."),
    ]:
        phone.shell(f"dumpsys battery {reason}")
        phone.wait("Servers paused")
        phone.wait(words, is_part=True)
        phone.picture("paused")
        until(lambda: not is_there(test.address), 30, "the server goes on")
        phone.shell("dumpsys battery reset; dumpsys battery set temp 300")
        until(lambda: is_there(test.address), 60, "the server doesn't come back")
        phone.gone("Servers paused")
    phone.shell("dumpsys battery reset")


@step
def works_while_the_phone_sleeps(test):
    phone = test.phone
    phone.shell("input keyevent KEYCODE_SLEEP")
    phone.shell("dumpsys battery unplug")
    phone.shell("dumpsys deviceidle enable; dumpsys deviceidle force-idle")
    check("IDLE" in phone.shell("dumpsys deviceidle get deep"), "it doesn't sleep")
    for _ in range(12):
        check(is_there(test.address), "the server sleeps, too")
        time.sleep(5)
    phone.shell("dumpsys deviceidle unforce; dumpsys battery reset")
    phone.shell("input keyevent KEYCODE_WAKEUP; wm dismiss-keyguard")


@step
def comes_back_after_android_ends_it(test):
    phone = test.phone
    phone.shell("input keyevent KEYCODE_HOME")
    before = phone.process()
    phone.as_root(f"kill -9 {before}")
    until(lambda: phone.process() not in ("", before), 60, "the app stays away")
    until(lambda: is_there(test.address), 60, "the server stays away")


@step
def comes_back_after_a_restart(test):
    test.phone.restart()
    until(lambda: is_there(test.address), 180, "the server stays away")


@step
def comes_back_after_an_update(test):
    test.phone.adb("install", "-r", str(test.app))
    until(lambda: is_there(test.address), 90, "the server stays away")


@step
def shows_everything_in_the_dark_and_large(test):
    phone = test.phone
    phone.shell("cmd uimode night yes || true")
    phone.shell("settings put system font_scale 1.3")
    phone.open()
    phone.wait("Connected · can manage")
    phone.picture("dark-home")
    phone.tap("my-site")
    phone.wait("Replace files")
    phone.picture("dark-server")
    phone.back()
    phone.tap("About and settings")
    phone.wait("Allowed", is_part=True)
    phone.picture("dark-about")
    phone.shell("settings put system font_scale 1.0")
    phone.wait("Battery protection")
    log = phone.wait(name="diagnostics").get("text")
    print(log)
    phone.back()


@step
def forgets_a_device(test):
    phone = test.phone
    phone.tap("Connected · can manage")
    # Old versions add whether it is on.
    phone.wait("Can manage servers on this phone", is_part=True)
    phone.picture("device")
    phone.tap("Remove device")
    phone.tap("Remove")
    phone.wait("Pair a computer", is_part=True)
    check(not is_there(test.address), "the computer still gets in")
    until(lambda: "no longer" in test.computer.sayw("devices"), 30, "the computer isn't told")


@step
def pairs_by_scanning_the_code(test):
    """The camera of the phone sees what the terminal shows."""
    phone, computer = test.phone, test.computer
    pairing = Terminal(computer.program, "pair")
    empty_line = r"\x1b\[38;5;16;48;5;231m +\x1b\[0m\r\n"
    pairing.wait(rf"scan this:.*(?:{empty_line}){{2}}\r\n")
    picture = phone.pictures.resolve() / "code.png"
    draw(pairing.said, picture)
    phone.adb("emu", "virtualscene-image", "wall", str(picture))
    phone.tap("Pair device")
    phone.tap("Scan code")
    phone.tap("While using the app", "Allow")
    phone.picture("scan")
    number = phone.text("number")
    pairing.wait("Type the number")
    pairing.type(number)
    phone.tap("Pair")
    phone.tap("Don't allow")
    check(pairing.end() == 0, f"the computer says: {pairing.said}")
    phone.wait("Connected")
    said = computer.sayw("devices")
    name = re.search(r"^(\S+) is connected", said, re.MULTILINE)
    check(name, said)
    try:
        computer.sayw("list", "--on", name[1])
    except Problem as problem:
        check("doesn't let this device manage it" in str(problem), str(problem))
    else:
        raise Problem("the computer may manage the phone")


def through_the_emulator(code):
    """Computers can't reach a phone that is only emulated, but a port on this one can lead there.
    Returns that port, and a code that leads to it. Old emulators have one more router inside,
    which lets nothing in, so there is no way."""
    data = base64.b32decode(code.removeprefix("sayw1").upper() + "=" * (-(len(code) - 5) % 8))
    # After a key and a secret, it says how many addresses there are, and the kind of the first.
    if data[49:53] != bytes([4, 10, 0, 2]):
        return None
    port = data[54:56]
    data = data[:48] + b"\x01\x04" + bytes([127, 0, 0, 1]) + port
    code = "sayw1" + base64.b32encode(data).decode().rstrip("=").lower()
    return int.from_bytes(port, "big"), code


@step
def pairs_by_showing_a_code(test):
    phone, computer = test.phone, test.computer
    phone.tap("Connected")
    phone.tap("Remove device")
    phone.tap("Remove")
    phone.tap("Pair device")
    phone.tap("Show code")
    phone.tap("Copy code")
    phone.wait("Copied")
    phone.picture("own-code")
    way = through_the_emulator(phone.text("own_code"))
    if way is None:
        return
    port, code = way
    phone.adb("emu", "redir", "add", f"udp:{port}:{port}")
    pairing = Terminal(computer.program, "pair", code)
    number = pairing.wait(r"type this number: (\d+)")[1]
    phone.type("1", name="typed_number")
    phone.tap("Pair")
    phone.wait("That isn't the number that the other device shows.")
    phone.picture("wrong-number")
    phone.shell("input keyevent KEYCODE_DEL")
    phone.type(number, name="typed_number")
    phone.tap("Pair")
    phone.wait("Number verified.", is_part=True)
    pairing.type("yes")
    phone.wait("Paired with", is_part=True)
    phone.tap("Allow")
    check(pairing.end() == 0, f"the computer says: {pairing.said}")
    # Unlike a real network, the emulator also leads to this computer at 10.0.2.2, where the phone
    # has just seen it. If the phone calls other addresses at the same time, answers from there
    # often claim to come from 127.0.0.1, and Android drops them. So it may stay offline.
    phone.wait("Connected · can manage", "Offline · can manage")


class Test:
    def __init__(self, app, program, pictures):
        self.app = app
        self.phone = Phone(pictures)
        self.computer = Computer(program)
        self.address = None

    def put_website(self, words):
        with tempfile.TemporaryDirectory() as folder:
            for path, text in {**FILES, "index.html": HOME.format(words)}.items():
                file = Path(folder, "my-site", path)
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_text(text)
            self.phone.shell("rm -rf /sdcard/Documents/my-site; mkdir -p /sdcard/Documents")
            self.phone.adb("push", f"{folder}/my-site", "/sdcard/Documents/")

    def run(self):
        phone = self.phone
        phone.shell("svc power stayon true; input keyevent KEYCODE_WAKEUP; wm dismiss-keyguard")
        phone.adb("install", str(self.app))
        self.put_website("Hello from a phone")
        for step in STEPS:
            started = time.monotonic()
            name = step.__name__.replace("_", " ")
            print(f"{name} ...", flush=True)
            step(self)
            print(f"{name}: fine ({time.monotonic() - started:.0f} s)", flush=True)
        phone.adb("uninstall", PACKAGE)


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    app, program, pictures = map(Path, sys.argv[1:])
    pictures.mkdir(parents=True, exist_ok=True)
    test = Test(app, program, pictures)
    try:
        test.run()
    except (Problem, subprocess.TimeoutExpired) as problem:
        print(f"PROBLEM: {problem}", flush=True)
        test.phone.picture("problem")
        found = "sayw|ActivityManager|AndroidRuntime|avc: *denied|Fatal signal|type=1326"
        log = test.phone.shell(f"logcat -d -t 4000 | grep -E {shlex.quote(found)} | tail -n 150 || true")
        print(log)
        try:
            print(test.phone.as_root(f"cat /data/user/0/{PACKAGE}/no_backup/program.txt || true"))
        except Problem as problem:
            print(problem)
        sys.exit(1)


main()
