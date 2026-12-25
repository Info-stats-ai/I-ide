#!/usr/bin/env python3
"""People working together in I, on one Linux or Windows machine.

Starts a test copy of the server, then real copies of the installed app as
Alice, Bob and Carol, and goes through what we check by hand on the Mac:

  1. two people in a session, a change by each reaching the other
  2. two AIs wanting the same function, and one function each
  3. a change that breaks a teammate's call
  4. a line typed by a person, saved, reaching the teammate
  5. a third person joining in the middle
  6. the server going away for a few seconds
  7. the same on a large project

An AI's change is made the way Claude Code or Codex makes one: through the
tools the app offers an outside AI (start_change, the file, finish_change).
No AI model is called and nothing reaches i-ide.dev.

Leaves pictures, logs and one line per check in $OUT (result.md). Needs only
Python's own library; on Linux also xvfb, openbox, xcompmgr, xdotool and
imagemagick. Used by the "I session check" workflow.
"""
import json
import os
import platform
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

WINDOWS = platform.system() == "Windows"
OUT = os.environ.get("OUT") or os.path.join(os.getcwd(), "session-check")
SERVER = os.environ.get("I_SERVER", "")
APP = os.environ.get("I_APP") or (
    os.path.join(os.environ.get("LOCALAPPDATA", ""), "Programs", "I", "I.exe")
    if WINDOWS
    else os.path.expanduser("~/.local/share/i-ide/i-ide")
)
LARGE_REPO = os.environ.get("LARGE_REPO", "")
PORT = 3917
BASE = f"http://127.0.0.1:{PORT}"
WORK = tempfile.mkdtemp(prefix="i-session-check-")
os.makedirs(OUT, exist_ok=True)
RESULT = os.path.join(OUT, "result.md")
open(RESULT, "w").close()
failed = False


def say(text):
    print(text, flush=True)
    with open(RESULT, "a", encoding="utf-8") as result:
        result.write(text + "\n")


def ok(text):
    say(f"- ok: {text}")


def fail(text):
    global failed
    failed = True
    say(f"- FAILED: {text}")


def note(text):
    say(f"- note: {text}")


def check(passed, good, bad=None):
    if passed:
        ok(good)
    else:
        fail(bad or good)
    return passed


# --- the server -------------------------------------------------------------

server = None


def start_server():
    global server
    environment = dict(os.environ, DATABASE_URL="sqlite:check.db?mode=rwc", JWT_SECRET="check-only", TEST_ACCOUNTS="1", PORT=str(PORT))
    log = open(os.path.join(OUT, "server.log"), "ab")
    server = subprocess.Popen([SERVER], cwd=WORK, env=environment, stdout=log, stderr=log)
    for _ in range(120):
        try:
            urllib.request.urlopen(f"{BASE}/sessions", timeout=2)
            return True
        except urllib.error.HTTPError:
            return True
        except OSError:
            time.sleep(0.5)
    return False


def stop_server():
    global server
    if server:
        server.kill()
        server.wait()
        server = None


def call(method, path, token=None, body=None):
    request = urllib.request.Request(BASE + path, method=method, data=json.dumps(body).encode() if body is not None else None)
    request.add_header("content-type", "application/json")
    if token:
        request.add_header("authorization", f"Bearer {token}")
    try:
        with urllib.request.urlopen(request, timeout=20) as answer:
            text = answer.read().decode()
    except urllib.error.HTTPError as error:
        text = error.read().decode()
    try:
        return json.loads(text) if text else {}
    except ValueError:
        return {"text": text}


# --- the screen -------------------------------------------------------------

def run(command, **more):
    return subprocess.run(command, capture_output=True, text=True, **more)


def start_screen():
    if WINDOWS or os.environ.get("DISPLAY"):
        return
    os.environ["DISPLAY"] = ":99"
    subprocess.Popen(["Xvfb", ":99", "-screen", "0", "1600x1000x24", "-nolisten", "tcp"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(2)
    subprocess.Popen(["openbox"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if shutil.which("xcompmgr"):
        subprocess.Popen(["xcompmgr"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(1)


def windows_now():
    """The big windows on the screen (Linux): ids of real app windows."""
    found = set()
    for identifier in run(["xdotool", "search", "--onlyvisible", "--name", ""]).stdout.split():
        size = dict(line.split("=", 1) for line in run(["xdotool", "getwindowgeometry", "--shell", identifier]).stdout.split() if "=" in line)
        if int(size.get("WIDTH", 0)) >= 600 and int(size.get("HEIGHT", 0)) >= 400:
            found.add(identifier)
    return found


def powershell(script):
    return run(["powershell", "-NoProfile", "-Command", script])


def picture(name, person=None):
    target = os.path.join(OUT, f"{name}.png")
    if WINDOWS:
        powershell(
            "Add-Type -AssemblyName System.Windows.Forms,System.Drawing;"
            "$s=[System.Windows.Forms.SystemInformation]::VirtualScreen;"
            "$b=New-Object System.Drawing.Bitmap $s.Width,$s.Height;"
            "$g=[System.Drawing.Graphics]::FromImage($b);$g.CopyFromScreen($s.Left,$s.Top,0,0,$b.Size);"
            f"$b.Save('{target}',[System.Drawing.Imaging.ImageFormat]::Png)"
        )
    elif person and person.window:
        grabbed = subprocess.run(["import", "-window", person.window, "png:-"], capture_output=True)
        subprocess.run(["convert", "-", "-background", "black", "-alpha", "remove", "-alpha", "off", target], input=grabbed.stdout, capture_output=True)
    else:
        run(["import", "-window", "root", target])


# --- a person and their app -------------------------------------------------

class Person:
    def __init__(self, name):
        self.name = name
        account = call("POST", "/auth/register", body={"email": f"{name}@example.test", "password": "check-only-password"})
        self.token, self.user_id = account.get("token"), account.get("user_id")
        self.data = os.path.join(WORK, f"{name}-data")
        self.project = None
        self.process = None
        self.window = None
        self.tools_url = None

    def open(self, project, link, extra=()):
        """Starts this person's app on `project` (None: no project of their own), in the session at `link`."""
        self.project = project
        os.makedirs(os.path.join(self.data, "config"), exist_ok=True)
        settings = {"collab_mode": "multi", "session": {"trust_all_worktrees": True}, "enable_language_server": False}
        with open(os.path.join(self.data, "config", "settings.json"), "w") as file:
            json.dump(settings, file)
        environment = dict(
            os.environ,
            BLUEPRINT_HTTP_URL=BASE,
            BLUEPRINT_SERVER_URL=f"ws://127.0.0.1:{PORT}/ws",
            BLUEPRINT_DEV_TOKEN=self.token,
            BLUEPRINT_DEV_USER_ID=self.user_id,
            I_IDE_API_URL=f"{BASE}/api",
            ZED_STATELESS="1",
            ZED_ALLOW_EMULATED_GPU="1",
        )
        arguments = [APP, "--user-data-dir", self.data] + ([project] if project else []) + list(extra) + [link]
        before = set() if WINDOWS else windows_now()
        log = open(os.path.join(OUT, f"{self.name}-output.log"), "ab")
        started = time.time()
        self.process = subprocess.Popen(arguments, env=environment, stdout=log, stderr=log)
        self.tools_url = None
        for _ in range(240):
            if self.process.poll() is not None:
                return None
            if not WINDOWS and not self.window:
                new = windows_now() - before
                if new:
                    self.window = sorted(new)[0]
            if not self.tools_url:
                self.tools_url = self.read_tools_url()
            if self.tools_url and (WINDOWS or self.window):
                return time.time() - started
            time.sleep(0.5)
        return None

    def log_text(self):
        try:
            with open(os.path.join(self.data, "logs", "i-ide.log"), encoding="utf-8", errors="replace") as file:
                return file.read()
        except OSError:
            return ""

    def read_tools_url(self):
        marker = "editor tools for external agents at "
        text = self.log_text()
        at = text.rfind(marker)
        if at < 0:
            return None
        return text[at + len(marker):].split()[0].strip()

    def tool(self, name, arguments):
        """One call to the app's tools for an outside AI: (answer, refused)."""
        try:
            with open(os.path.join(self.data, "editor_tools_token")) as file:
                key = file.read().strip()
        except OSError:
            return ("the app left no key for its tools", True)
        body = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": arguments}}
        request = urllib.request.Request(self.tools_url, method="POST", data=json.dumps(body).encode())
        request.add_header("content-type", "application/json")
        request.add_header("authorization", f"Bearer {key}")
        try:
            with urllib.request.urlopen(request, timeout=60) as answer:
                result = json.loads(answer.read().decode()).get("result", {})
        except (OSError, ValueError) as error:
            return (f"no answer: {error}", True)
        text = " ".join(part.get("text", "") for part in result.get("content", []))
        return (text, bool(result.get("isError")))

    def path(self, file):
        return os.path.join(self.project, file)

    def read(self, file):
        try:
            with open(self.path(file), encoding="utf-8", errors="replace", newline="") as handle:
                return handle.read().replace("\r\n", "\n")
        except OSError:
            return None

    def ai_changes(self, file, text, functions=None):
        """An outside AI's change to `file`: asks, writes, reports. Returns the two answers."""
        asked = self.tool("start_change", {"path": file, **({"functions": functions} if functions else {})})
        with open(self.path(file), "w", encoding="utf-8", newline="\n") as handle:
            handle.write(text)
        self.sent_at = time.time()
        done = self.tool("finish_change", {"paths": [file]})
        return asked, done

    def types(self, line):
        """A person typing a line at the end of the open file and saving it."""
        if WINDOWS:
            powershell(
                "Add-Type -AssemblyName System.Windows.Forms;$w=New-Object -ComObject WScript.Shell;"
                f"[void]$w.AppActivate({self.process.pid});Start-Sleep -Milliseconds 800;"
                "[System.Windows.Forms.SendKeys]::SendWait('^{END}');Start-Sleep -Milliseconds 300;"
                f"[System.Windows.Forms.SendKeys]::SendWait('{line}');Start-Sleep -Milliseconds 300;"
                "[System.Windows.Forms.SendKeys]::SendWait('^s')"
            )
        else:
            run(["xdotool", "windowactivate", "--sync", self.window])
            run(["xdotool", "key", "ctrl+End"])
            run(["xdotool", "type", "--delay", "40", line])
            run(["xdotool", "key", "ctrl+s"])
        self.sent_at = time.time()

    def hide_window(self):
        """Puts the window away, so the machine isn't busy drawing it."""
        if WINDOWS:
            powershell(
                "Add-Type -Namespace SessionCheck -Name Win -MemberDefinition '[DllImport(\"user32.dll\")] public static extern bool ShowWindow(System.IntPtr window, int how);';"
                f"[void][SessionCheck.Win]::ShowWindow((Get-Process -Id {self.process.pid}).MainWindowHandle, 6)"
            )
        elif self.window:
            run(["xdotool", "windowminimize", self.window])

    def memory_mb(self):
        if not self.process or self.process.poll() is not None:
            return None
        try:
            if WINDOWS:
                answer = run(["tasklist", "/FI", f"PID eq {self.process.pid}", "/FO", "CSV", "/NH"]).stdout
                return int("".join(character for character in answer.strip().split('","')[-1] if character.isdigit())) // 1024
            with open(f"/proc/{self.process.pid}/status") as status:
                for line in status:
                    if line.startswith("VmRSS:"):
                        return int(line.split()[1]) // 1024
        except (OSError, ValueError, IndexError):
            pass
        return None

    def running(self):
        return self.process is not None and self.process.poll() is None

    def close(self):
        if self.process:
            self.process.kill()
            self.process.wait()
        self.process, self.window = None, None

    def keep_logs(self):
        logs = os.path.join(self.data, "logs")
        if os.path.isdir(logs):
            shutil.copytree(logs, os.path.join(OUT, f"{self.name}-logs"), dirs_exist_ok=True)


def reaches(sender, receiver, file, text, within=30):
    """How long after `sender` sent it `receiver`'s copy of `file` reads `text`; None if it never does."""
    deadline = sender.sent_at + within
    while time.time() < deadline:
        if receiver.read(file) == text:
            return time.time() - sender.sent_at
        time.sleep(0.05)
    return None


def speed(first, second):
    """The app's own speed: changes back and forth with the windows put away.

    A test machine has no graphics card and draws every window with its
    processor, which is most of what it does while three apps are open. With
    the windows away, what is left is the time the app and the server take.
    """
    busy = os.getloadavg()[0] if hasattr(os, "getloadavg") else None
    for person in (first, second):
        person.hide_window()
    time.sleep(8)
    text = first.read("notes.md") or ""
    answered, arrived = [], []
    for turn in range(8):
        sender, receiver = (first, second) if turn % 2 == 0 else (second, first)
        text += f"speed {turn}\n"
        sender.tool("start_change", {"path": "notes.md"})
        with open(sender.path("notes.md"), "w", encoding="utf-8", newline="\n") as handle:
            handle.write(text)
        sender.sent_at = time.time()
        sender.tool("finish_change", {"paths": ["notes.md"]})
        answered.append(time.time() - sender.sent_at)
        took = reaches(sender, receiver, "notes.md", text, within=20)
        if took is None:
            fail("with the windows away, a change didn't arrive within 20 seconds")
            return
        arrived.append(took)
        time.sleep(1)
    middle = sorted(arrived)[len(arrived) // 2]
    quiet = os.getloadavg()[0] if hasattr(os, "getloadavg") else None
    note(
        f"with the windows put away, 8 changes reached the teammate in {', '.join(f'{took:.2f}' for took in arrived)} s "
        f"(best {min(arrived):.2f} s, typical {middle:.2f} s); the app answered its AI in {sorted(answered)[len(answered) // 2] * 1000:.0f} ms"
        + (f"; the machine's load was {busy:.1f} with the windows drawn and {quiet:.1f} with them away, on {os.cpu_count()} processors" if busy is not None else f", on {os.cpu_count()} processors")
    )


def freed_before_the_code(first, second, turns=10):
    """One AI finishes a function and the other asks for it at once.

    The danger: the function is freed a moment before the new code reaches
    the teammate, and an AI let in during that moment changes the old code
    without knowing the work is already done. Counts how often the second AI
    is let in before its copy holds the first one's change.
    """
    text = first.read("cart.py")
    if "# step 0" not in text:
        text = text.replace("def total(prices", "# step 0\ndef total(prices", 1)
        first.ai_changes("cart.py", text, ["total"])
        if reaches(first, second, "cart.py", text) is None:
            fail("the two copies of cart.py didn't come together before the check of freeing a function")
            return
    early, gaps, never = 0, [], 0
    for turn in range(turns):
        sender, asker = (first, second) if turn % 2 == 0 else (second, first)
        before = sender.read("cart.py")
        after = before.replace(f"# step {turn}", f"# step {turn + 1}", 1)
        granted, _ = sender.tool("start_change", {"path": "cart.py", "functions": ["total"]})
        with open(sender.path("cart.py"), "w", encoding="utf-8", newline="\n") as handle:
            handle.write(after)
        seen = {}

        def ask():
            # Asks again and again, as an AI told "not yet" does, until it is let in.
            deadline = time.time() + 15
            while time.time() < deadline:
                _, refused = asker.tool("start_change", {"path": "cart.py", "functions": ["total"]})
                if not refused:
                    seen["let_in"] = time.time()
                    seen["had_the_code"] = asker.read("cart.py") == after
                    return
                time.sleep(0.005)

        asking = threading.Thread(target=ask)
        asking.start()
        time.sleep(0.05)
        sender.sent_at = time.time()
        sender.tool("finish_change", {"paths": ["cart.py"]})
        asking.join()
        arrived = reaches(sender, asker, "cart.py", after, within=15)
        if "let_in" not in seen or arrived is None:
            never += 1
        elif not seen["had_the_code"]:
            early += 1
            gaps.append(sender.sent_at + arrived - seen["let_in"])
        # The asker gives the function back only once it has the new code, so
        # this check never sends old code over the new itself.
        asker.tool("finish_change", {"paths": ["cart.py"]})
        time.sleep(0.5)
    if never:
        fail(f"freeing a function: {never} of {turns} times the second AI was never let in, or the code never arrived")
    check(
        early == 0,
        f"a freed function always comes with its new code: {turns} of {turns} times the second AI had the change before it was let in",
        f"{early} of {turns} times the second AI was let into a function before the new code had reached it"
        + (f" (the code came {min(gaps) * 1000:.0f} to {max(gaps) * 1000:.0f} ms later)" if gaps else ""),
    )


def session(lead, others, name):
    made = call("POST", "/sessions", lead.token, {"name": name, "goal": "Check it together", "has_leader": False})
    identifier, invite = made.get("session", {}).get("id"), made.get("invite_token")
    for person in others:
        let_in(lead, person, identifier, invite)
    return identifier, invite


def let_in(lead, person, identifier, invite):
    call("POST", f"/sessions/{identifier}/join", person.token, {"invite": invite})
    call("PUT", f"/sessions/{identifier}/join-requests/{person.user_id}", lead.token, {"approve": True})


def project(folder):
    os.makedirs(folder)
    files = {
        "cart.py": "def total(prices):\n    return sum(prices)\n\n\ndef count(prices):\n    return len(prices)\n",
        "checkout.py": "from cart import total\n\n\ndef pay(prices):\n    return total(prices)\n",
        "notes.md": "# Notes\n\n",
    }
    for name, text in files.items():
        with open(os.path.join(folder, name), "w", encoding="utf-8", newline="\n") as file:
            file.write(text)
    git(folder, "init", "-q")
    git(folder, "add", "-A")
    git(folder, "-c", "user.name=check", "-c", "user.email=check@example.test", "commit", "-qm", "Start")
    return folder


def git(folder, *arguments):
    return run(["git", "-C", folder, *arguments])


def seconds(value):
    return f"{value:.2f} s"


# --- the round --------------------------------------------------------------

def small_project_round():
    say("#### Two people, then three, on a small project")
    alice, bob, carol = Person("alice"), Person("bob"), Person("carol")
    if not check(bool(alice.token and bob.token and carol.token), "three test people have accounts on the test server", "the test server didn't make the test accounts"):
        return [alice, bob, carol]
    identifier, invite = session(alice, [bob], "shop")
    link = f"i-ide://i-mode/join/{identifier}.{invite}"
    for person in (alice, bob):
        took = person.open(project(os.path.join(WORK, f"{person.name}-shop")), link, extra=[os.path.join(WORK, f"{person.name}-shop", "notes.md")])
        if not check(took is not None, f"{person.name.capitalize()}'s I opens in the session ({seconds(took or 0)})", f"{person.name.capitalize()}'s I didn't open"):
            return [alice, bob, carol]
    time.sleep(15)
    picture("1-alice-in-the-session", alice)
    picture("1-bob-in-the-session", bob)

    # 1. A change by each reaches the other.
    cart = alice.read("cart.py")
    first = cart.replace("return sum(prices)", "return round(sum(prices), 2)")
    asked, done = alice.ai_changes("cart.py", first, ["total"])
    took = reaches(alice, bob, "cart.py", first)
    if took is None:
        # The session may not have been up yet: the same change once more.
        time.sleep(10)
        asked, done = alice.ai_changes("cart.py", first, ["total"])
        took = reaches(alice, bob, "cart.py", first)
    check(took is not None, f"a change by Alice's AI reaches Bob in {seconds(took or 0)}", f"a change by Alice's AI never reached Bob (the app said: {asked[0][:120]} / {done[0][:120]})")
    second = first.replace("return len(prices)", "return len(list(prices))")
    asked, done = bob.ai_changes("cart.py", second, ["count"])
    took = reaches(bob, alice, "cart.py", second)
    check(took is not None, f"a change by Bob's AI reaches Alice in {seconds(took or 0)}", f"a change by Bob's AI never reached Alice (the app said: {asked[0][:120]} / {done[0][:120]})")

    # 2. Two AIs and one function.
    mine, _ = alice.tool("start_change", {"path": "cart.py", "functions": ["total"]})
    theirs, refused = bob.tool("start_change", {"path": "cart.py", "functions": ["total"]})
    held = refused or "alice" in theirs.lower() or "already" in theirs.lower() or "another" in theirs.lower()
    check(held, f"Bob's AI is told that total() is taken: \"{theirs[:140]}\"", f"Bob's AI was let into total() while Alice's AI had it: \"{theirs[:140]}\"")
    other, refused = bob.tool("start_change", {"path": "cart.py", "functions": ["count"]})
    check(not refused, "Bob's AI may still change count() in the same file", f"Bob's AI was kept out of count() too: \"{other[:140]}\"")
    alice.tool("finish_change", {"paths": ["cart.py"]})
    bob.tool("finish_change", {"paths": ["cart.py"]})
    time.sleep(2)
    after, refused = bob.tool("start_change", {"path": "cart.py", "functions": ["total"]})
    check(not refused and "alice" not in after.lower(), "once Alice's AI is done, Bob's AI gets total()", f"total() stayed taken after Alice's AI was done: \"{after[:140]}\"")
    bob.tool("finish_change", {"paths": ["cart.py"]})

    # One AI finishes and the other asks at once.
    freed_before_the_code(alice, bob)

    # 3. A change that breaks a teammate's call.
    broken = alice.read("cart.py").replace("def total(prices):", "def total(prices, tax):")
    asked, done = alice.ai_changes("cart.py", broken, ["total"])
    check("checkout" in done[0].lower(), f"Alice's AI hears which call its change breaks: \"{done[0][:160]}\"", f"nothing was said about the call in checkout.py that the change breaks: \"{done[0][:160]}\"")
    took = reaches(alice, bob, "cart.py", broken)
    check(took is not None, f"that change reaches Bob in {seconds(took or 0)}", "that change never reached Bob")
    picture("3-bob-after-the-breaking-change", bob)

    # 4. A person typing.
    line = "typed by Alice in the session check"
    alice.types(line)
    wanted = None
    for _ in range(100):
        text = alice.read("notes.md")
        if text and line in text:
            wanted = text
            break
        time.sleep(0.1)
    if check(wanted is not None, "a line Alice types is saved to her file", "the line Alice typed didn't reach her own file (the keys may have gone to another window)"):
        took = reaches(alice, bob, "notes.md", wanted)
        check(took is not None, f"the typed line reaches Bob in {seconds(took or 0)}", "the typed line never reached Bob")
    picture("4-alice-after-typing", alice)

    # 5. A third person joins in the middle, with the project as it was at the start.
    let_in(alice, carol, identifier, invite)
    took = carol.open(project(os.path.join(WORK, "carol-shop")), link)
    if check(took is not None, f"Carol's I opens in the running session ({seconds(took or 0)})", "Carol's I didn't open"):
        caught_up = None
        started = time.time()
        while time.time() - started < 60:
            if all(carol.read(file) == alice.read(file) for file in ("cart.py", "notes.md")):
                caught_up = time.time() - started
                break
            time.sleep(0.2)
        check(caught_up is not None, f"Carol's copy catches up with what she missed in {seconds(caught_up or 0)}", "Carol's copy never caught up with the changes made before she joined")
        third = alice.read("checkout.py").replace("return total(prices)", "return total(prices, 0)")
        carol.ai_changes("checkout.py", third, ["pay"])
        took_alice, took_bob = reaches(carol, alice, "checkout.py", third), reaches(carol, bob, "checkout.py", third)
        check(took_alice is not None and took_bob is not None, f"a change by Carol's AI reaches Alice in {seconds(took_alice or 0)} and Bob in {seconds(took_bob or 0)}", "a change by Carol's AI didn't reach both teammates")
        picture("5-carol-joined", carol)

    # 6. The server goes away for a few seconds.
    stop_server()
    time.sleep(6)
    if check(start_server(), "the test server is back after 6 seconds away", "the test server didn't come back"):
        time.sleep(20)
        fourth = alice.read("notes.md") + "after the server came back\n"
        alice.ai_changes("notes.md", fourth)
        took = reaches(alice, bob, "notes.md", fourth, within=60)
        if took is None:
            time.sleep(15)
            alice.ai_changes("notes.md", fourth)
            took = reaches(alice, bob, "notes.md", fourth, within=60)
        check(took is not None, f"after the server came back, a change reaches Bob in {seconds(took or 0)}", "after the server came back, a change no longer reached Bob")

    # How fast it is when the machine isn't busy drawing windows.
    if alice.running() and bob.running():
        speed(alice, bob)

    # Everyone ends with the same files.
    time.sleep(3)
    same = all(alice.read(file) == person.read(file) for person in (bob, carol) if person.running() for file in ("cart.py", "checkout.py", "notes.md"))
    check(same, "everyone's files are the same at the end", "the three copies differ at the end")
    for person in (alice, bob, carol):
        if person.process:
            check(person.running(), f"{person.name.capitalize()}'s I is still running ({person.memory_mb()} MB)", f"{person.name.capitalize()}'s I closed by itself")
    return [alice, bob, carol]


def large_project_round():
    say("#### Two people on a large project")
    source = os.path.join(WORK, "large")
    if WINDOWS:
        run(["git", "config", "--global", "core.longpaths", "true"])
    started = time.time()
    cloned = run(["git", "clone", "-q", "--depth", "1", LARGE_REPO, source])
    if not check(cloned.returncode == 0, f"the large project is fetched ({seconds(time.time() - started)})", f"the large project couldn't be fetched: {cloned.stderr[:160]}"):
        return []
    files = len(git(source, "ls-files").stdout.splitlines())
    megabytes = sum(os.path.getsize(os.path.join(folder, name)) for folder, _, names in os.walk(source) if ".git" not in folder.split(os.sep) for name in names) // 1_000_000
    note(f"the large project has {files:,} files, {megabytes:,} MB")
    people = [Person("dana"), Person("eli")]
    identifier, invite = session(people[0], people[1:], "large")
    link = f"i-ide://i-mode/join/{identifier}.{invite}"
    for person in people:
        copy = os.path.join(WORK, f"{person.name}-large")
        run(["git", "clone", "-q", "--depth", "1", "file://" + source.replace(os.sep, "/"), copy])
        took = person.open(copy, link)
        if not check(took is not None, f"{person.name.capitalize()}'s I opens the large project in the session ({seconds(took or 0)})", f"{person.name.capitalize()}'s I didn't open the large project"):
            return people
    time.sleep(30)
    dana, eli = people
    readme = next((name for name in sorted(os.listdir(source)) if name.lower().startswith("readme")), None)
    if not check(readme is not None, f"a file to change is found ({readme})", "no README to change in the large project"):
        return people
    text = dana.read(readme) + "\nchanged in the session check\n"
    asked, done = dana.ai_changes(readme, text)
    took = reaches(dana, eli, readme, text, within=60)
    if took is None:
        time.sleep(20)
        asked, done = dana.ai_changes(readme, text)
        took = reaches(dana, eli, readme, text, within=60)
    check(took is not None, f"on the large project a change reaches the teammate in {seconds(took or 0)}", f"on the large project a change never reached the teammate (the app said: {asked[0][:120]} / {done[0][:120]})")
    back = text + "and back again\n"
    eli.ai_changes(readme, back)
    took = reaches(eli, dana, readme, back, within=60)
    check(took is not None, f"and one comes back in {seconds(took or 0)}", "the change the other way never arrived")
    for person in people:
        check(person.running(), f"{person.name.capitalize()}'s I is still running on the large project ({person.memory_mb()} MB)", f"{person.name.capitalize()}'s I closed by itself on the large project")
    picture("7-large-project", dana)
    return people


def main():
    say(f"### People working together in I on {platform.system()} ({platform.platform()})")
    if not os.path.exists(APP):
        fail(f"I isn't installed at {APP}")
        return
    start_screen()
    if not check(start_server(), "the test server starts", "the test server didn't start (see server.log)"):
        return
    everyone = []
    try:
        everyone += small_project_round()
        for person in everyone:
            person.close()
        if LARGE_REPO:
            everyone += large_project_round()
    finally:
        for person in everyone:
            person.close()
            person.keep_logs()
        stop_server()
    crashes = [person.name for person in everyone if "panicked at" in person.log_text()]
    check(not crashes, "no crash in anyone's log", f"a crash inside the app, in the log of: {', '.join(crashes)}")


main()
summary = os.environ.get("GITHUB_STEP_SUMMARY")
if summary:
    with open(RESULT, encoding="utf-8") as result, open(summary, "a", encoding="utf-8") as target:
        target.write(result.read())
sys.exit(1 if failed else 0)
