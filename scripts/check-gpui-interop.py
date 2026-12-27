#!/usr/bin/env python3
"""Exercise the GPUI room and phone protocols against the original .NET implementations."""
import argparse
from contextlib import contextmanager, nullcontext
import json
import os
from pathlib import Path
import re
import secrets
import socket
import subprocess
import tempfile
import time
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
CARGO = ["cargo", "test", "--manifest-path", "src/BlackPearl.Gpui/Cargo.toml",
         "--locked", "--features", "desktop-interop,stable-desktop"]


def build(project, destination, source, env):
    args = ["dotnet", "restore", project, "--locked-mode"]
    if source:
        args.extend(["--source", source])
    subprocess.run(args, env=env, cwd=ROOT, check=True)
    subprocess.run(["dotnet", "build", project, "-c", "Release", "--no-restore", "-o", destination],
                   env=env, cwd=ROOT, check=True)


def address(service, log, relay):
    deadline = time.monotonic() + 20
    while service.poll() is None and time.monotonic() < deadline:
        match = re.search(rb"Now listening on:\s*(http://127\.0\.0\.1:\d+)\s", log.read_bytes())
        if match:
            url = match[1].decode("ascii")
            local = urllib.request.build_opener(urllib.request.ProxyHandler({}))
            with local.open(url + "/health", timeout=5) as reply:
                health = json.load(reply)
            if (health["protocol"] != 2 or health["remote"] != 1 or health["stunConfigured"]
                    or health["relayConfigured"] != relay or health["tmdbRelay"]):
                raise RuntimeError("Unexpected service protocol or external service configuration")
            return url
        time.sleep(0.1)
    raise RuntimeError("The local BlackPearl server failed to start")


@contextmanager
def process(args, root, log, env):
    with log.open("wb") as out:
        child = subprocess.Popen(args, cwd=root, stdout=out, stderr=subprocess.STDOUT, env=env)
        try:
            yield child
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()


@contextmanager
def tcp_relay(root, binary, env):
    # One disposable coturn instance, accepting TCP on loopback only. Only
    # the local room server knows the shared key. Peers get expiring logins.
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    secret = secrets.token_hex(32)
    config = root / "turn.conf"
    config.write_text(f"""listening-ip=127.0.0.1
listening-port={port}
relay-ip=127.0.0.1
relay-threads=1
realm=interop.local
use-auth-secret
static-auth-secret={secret}
allow-loopback-peers
denied-peer-ip=0.0.0.0-255.255.255.255
allowed-peer-ip=127.0.0.1
denied-peer-ip=::-ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff
no-udp
no-tcp-relay
no-dtls
no-tls
no-cli
no-multicast-peers
no-stun
pidfile={root / "turn.pid"}
userdb={root / "turn.db"}
log-file=stdout
""", encoding="ascii")
    with process([binary, "-c", str(config)], root, root / "turn.log", env) as relay:
        deadline = time.monotonic() + 10
        while relay.poll() is None and time.monotonic() < deadline:
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=1):
                    break
            except OSError:
                time.sleep(0.1)
        else:
            raise RuntimeError("Local TCP relay failed to start")
        yield dict(BLACKPEARL_TURN=f"turn:127.0.0.1:{port}?transport=tcp",
                   BLACKPEARL_TURN_SECRET=secret, BLACKPEARL_FORCE_RELAY="true")


def check(root, source, turnserver):
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith((
        "BLACKPEARL_", "WATCHROOM_", "ASPNETCORE_", "CLOUDFLARE_", "SENTRY_", "LOGGING__",
        "KESTREL__", "DOTNET_URLS"))}
    env.update(BLACKPEARL_DATA=str(root / "data"), BLACKPEARL_TMDB_RELAY="false",
               BLACKPEARL_PHONE_LAN="off", NO_PROXY="127.0.0.1,localhost", no_proxy="127.0.0.1,localhost")
    build("src/BlackPearl.Server/BlackPearl.Server.csproj", root / "server", source, env)
    build("tests/BlackPearl.GpuiInterop/BlackPearl.GpuiInterop.csproj", root / "peer", source, env)
    subprocess.run(CARGO + ["--no-run"], env=env, cwd=ROOT, check=True)
    log = root / "service.log"
    relay = tcp_relay(root, turnserver, env) if turnserver else nullcontext({})
    if turnserver:
        env["BLACKPEARL_TURN_TLS"] = "only"
    with relay as settings:
        args = ["dotnet", root / "server/BlackPearl.Server.dll", "--urls", "http://127.0.0.1:0"]
        with process(args, root, log, {**env, **settings}) as service:
            env["BLACKPEARL_TEST_SERVER"] = address(service, log, bool(turnserver))
            env["BLACKPEARL_TEST_PEER"] = str(root / "peer/BlackPearl.GpuiInterop.dll")
            result = subprocess.run(CARGO + ["desktop_interop_", "--", "--ignored", "--nocapture",
                                             "--test-threads=1"], env=env, cwd=ROOT, stdout=subprocess.PIPE)
            print(result.stdout.decode(errors="replace"), end="")
            result.check_returncode()
            if b"test result: ok. 3 passed" not in result.stdout:
                raise RuntimeError("Expected the library, room and phone tests to run")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", help="Optional local NuGet package source for offline testing")
    parser.add_argument("--turnserver", type=Path, help="Path to coturn to force both peers through a local TCP relay")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="blackpearl-interop-") as scratch:
        check(Path(scratch), args.source, args.turnserver.resolve() if args.turnserver else None)
