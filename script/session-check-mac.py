#!/usr/bin/env python3
"""The gap and speed checks of session-check.py, on a Mac.

  script/session-check-mac.py

Runs the same code as the Linux and Windows check, with two real copies of
the app as built here (target/debug/i-ide, or $I_APP) and a test copy of
the server (~/blueprint-server/target/debug/blueprint-server, or $I_SERVER):
  1. a freed function always comes with its new code (10 hand-overs)
  2. how long a lone change takes to reach the teammate (10 changes)

Two app windows open for about two minutes. Stop the demo first: both use
port 3917. Results go to $OUT (default: session-check-mac in the system's
temporary folder).
"""
import os
import statistics
import sys
import time

import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
os.environ.setdefault("I_APP", os.path.join(HERE, "..", "target", "debug", "i-ide"))
os.environ.setdefault("I_SERVER", os.path.expanduser("~/blueprint-server/target/debug/blueprint-server"))
os.environ.setdefault("OUT", os.path.join(tempfile.gettempdir(), "session-check-mac"))

source = open(os.path.join(HERE, "session-check.py")).read()
# Everything but the run at the end.
source = source[: source.rindex("\nmain()\n")]
space = {"__name__": "session_check"}
exec(compile(source, "session-check.py", "exec"), space)

# No xdotool or ImageMagick here: the app's window is taken as there once
# its tools answer, and no pictures are taken.
calls = {"count": 0}


def windows_now():
    calls["count"] += 1
    return set() if calls["count"] % 2 == 1 else {"mac"}


def reaches(sender, receiver, file, text, within=30):
    deadline = sender.sent_at + within
    while time.time() < deadline:
        if receiver.read(file) == text:
            return time.time() - sender.sent_at
        time.sleep(0.004)
    return None


MAC_LOG = os.path.expanduser("~/Library/Logs/i-ide/i-ide.log")


def read_tools_url(person):
    """On a Mac every copy of the app writes to one log: the address that
    takes this person's own key is theirs."""
    import json
    import urllib.request

    marker = "editor tools for external agents at "
    try:
        with open(MAC_LOG, encoding="utf-8", errors="replace") as file:
            text = file.read()[-200000:]
        with open(os.path.join(person.data, "editor_tools_token")) as file:
            key = file.read().strip()
    except OSError:
        return None
    addresses = []
    for part in text.split(marker)[1:]:
        address = part.split()[0].strip()
        if address not in addresses:
            addresses.append(address)
    for address in reversed(addresses[-6:]):
        body = {"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}
        request = urllib.request.Request(address, method="POST", data=json.dumps(body).encode())
        request.add_header("content-type", "application/json")
        request.add_header("authorization", f"Bearer {key}")
        try:
            with urllib.request.urlopen(request, timeout=3) as answer:
                if "result" in json.loads(answer.read().decode()):
                    return address
        except (OSError, ValueError):
            continue
    return None


space["Person"].read_tools_url = read_tools_url
space["windows_now"] = windows_now
space["picture"] = lambda *args, **more: None
space["reaches"] = reaches
say, check, fail = space["say"], space["check"], space["fail"]
Person, session, project = space["Person"], space["session"], space["project"]
WORK = space["WORK"]

say("### The gap and the speed, on this Mac")
if not space["start_server"]():
    fail("the test server didn't start")
    sys.exit(1)
alice, bob = Person("alice"), Person("bob")
try:
    identifier, invite = session(alice, [bob], "shop")
    link = f"i-ide://i-mode/join/{identifier}.{invite}"
    for person in (alice, bob):
        took = person.open(project(os.path.join(WORK, f"{person.name}-shop")), link, extra=[os.path.join(WORK, f"{person.name}-shop", "notes.md")])
        if took is None:
            fail(f"{person.name}'s I didn't open")
            raise SystemExit(1)
        say(f"- ok: {person.name.capitalize()}'s I opens in the session ({took:.1f} s)")
    time.sleep(15)

    cart = alice.read("cart.py")
    first = cart.replace("return sum(prices)", "return round(sum(prices), 2)")
    alice.ai_changes("cart.py", first, ["total"])
    took = reaches(alice, bob, "cart.py", first)
    if took is None:
        time.sleep(10)
        alice.ai_changes("cart.py", first, ["total"])
        took = reaches(alice, bob, "cart.py", first)
    check(took is not None, f"a change by Alice's AI reaches Bob ({(took or 0):.2f} s)", "a change by Alice's AI never reached Bob")
    time.sleep(2)

    space["freed_before_the_code"](alice, bob)
    time.sleep(2)

    # A lone change, ten times, each after a quiet moment.
    times = []
    text = alice.read("cart.py")
    for turn in range(10):
        sender, receiver = (alice, bob) if turn % 2 == 0 else (bob, alice)
        text = sender.read("cart.py").rstrip("\n") + f"\n# lone change {turn}\n"
        sender.ai_changes("cart.py", text, ["count"])
        took = reaches(sender, receiver, "cart.py", text, within=15)
        if took is None:
            fail(f"lone change {turn} never arrived")
        else:
            times.append(took)
        time.sleep(1.0)
    # The same on a file that is open in both editors (notes.md): an outside
    # AI writes it while the editor still shows the old text.
    open_times = []
    for turn in range(8):
        sender, receiver = (alice, bob) if turn % 2 == 0 else (bob, alice)
        text = (sender.read("notes.md") or "") + f"open in the editor {turn}\n"
        sender.ai_changes("notes.md", text)
        took = reaches(sender, receiver, "notes.md", text, within=15)
        if took is None:
            fail(f"a change to a file open in the editor never arrived (turn {turn})")
            break
        open_times.append(took)
        time.sleep(1.0)
    if len(open_times) == 8:
        say(f"- ok: a change to a file open in the editor reaches the teammate in {statistics.median(open_times) * 1000:.0f} ms typically (slowest {max(open_times) * 1000:.0f}), over 8 changes")
    if times:
        say(f"- ok: a lone change reaches the teammate in {statistics.median(times) * 1000:.0f} ms typically (fastest {min(times) * 1000:.0f}, slowest {max(times) * 1000:.0f}), over {len(times)} changes")
finally:
    for person in (alice, bob):
        person.close()
        person.keep_logs()
    space["stop_server"]()
sys.exit(1 if space["failed"] else 0)
