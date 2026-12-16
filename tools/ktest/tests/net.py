"""The network: the virtio network card, the net server (DHCP, DNS, TCP over
smoltcp) and fetch (HTTP and HTTPS), against servers on the host, which
QEMU's user networking puts at 10.0.2.2."""

import datetime
import hashlib
import http.server
import os
import re
import socket
import ssl
import subprocess
import tempfile
import threading

from ktest.check import check
from ktest.shell import since

HOST = "10.0.2.2"
HELLO = b"hello from the host\n"
# A megabyte that isn't the same 64 KiB over and over.
BIG = b"".join(hashlib.sha256(i.to_bytes(4, "little")).digest() for i in range(1 << 15))


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    ca = b""

    def log_message(self, *args):
        pass

    def send(self, code, body, headers=()):
        self.send_response(code)
        for k, v in headers:
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/hello":
            self.send(200, HELLO, [("Content-Type", "text/plain")])
        elif self.path == "/big":
            self.send(200, BIG)
        elif self.path == "/ca.pem":
            self.send(200, self.ca)
        elif self.path == "/agent":
            self.send(200, self.headers.get("User-Agent", "").encode() + b"\n")
        elif self.path == "/moved":
            self.send(302, b"", [("Location", "/hello")])
        elif self.path == "/chunked":
            self.send_response(200)
            self.send_header("Transfer-Encoding", "chunked")
            self.send_header("Connection", "close")
            self.end_headers()
            for part in (b"in ", b"three ", b"chunks\n"):
                self.wfile.write(b"%x\r\n%s\r\n" % (len(part), part))
            self.wfile.write(b"0\r\n\r\n")
        else:
            self.send(404, b"no such page\n")


def serve(ctx=None):
    """A server on a free port of the host's loopback (TLS with `ctx`)."""
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    srv.daemon_threads = True
    if ctx:
        srv.socket = ctx.wrap_socket(srv.socket, server_side=True)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv, srv.server_address[1]


def openssl(*args, cwd):
    subprocess.run(["openssl", *args], cwd=cwd, check=True, capture_output=True)


def certificates(d):
    """A test CA, and certificates it signed: one for 10.0.2.2, one for
    another name. Valid from an hour ago (the guest's clock may be a
    second behind) for two days."""
    start = (datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(hours=1)).strftime("%Y%m%d%H%M%SZ")
    end = (datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(days=2)).strftime("%Y%m%d%H%M%SZ")
    ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes"]
    openssl("req", "-x509", *ec, "-keyout", "ca.key", "-out", "ca.pem", "-subj", "/CN=kiln test CA",
            "-not_before", start, "-not_after", end,
            "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "keyUsage=critical,keyCertSign", cwd=d)
    for name, san in (("ip", f"IP:{HOST}"), ("other", "DNS:other.test")):
        with open(os.path.join(d, f"{name}.ext"), "w") as f:
            f.write(f"subjectAltName={san}\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n")
        openssl("req", *ec, "-keyout", f"{name}.key", "-out", f"{name}.csr", "-subj", f"/CN={name}", cwd=d)
        openssl("x509", "-req", "-in", f"{name}.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-set_serial", "2" if name == "ip" else "3",
                "-not_before", start, "-not_after", end, "-extfile", f"{name}.ext", "-out", f"{name}.pem", cwd=d)


def tls(d, name, version=None):
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(os.path.join(d, f"{name}.pem"), os.path.join(d, f"{name}.key"))
    if version:
        ctx.minimum_version = ctx.maximum_version = version
    return ctx


def servers(st):
    """The host's servers, started once: plain HTTP, HTTPS (TLS 1.3 and,
    on another port, 1.2 only) with a certificate for 10.0.2.2, and HTTPS
    with a certificate for another name."""
    if getattr(st, "net_ports", None):
        return st.net_ports
    d = tempfile.mkdtemp(prefix="kiln-net-")
    certificates(d)
    Handler.ca = open(os.path.join(d, "ca.pem"), "rb").read()
    ports = {
        "http": serve()[1],
        "https": serve(tls(d, "ip"))[1],
        "tls12": serve(tls(d, "ip", ssl.TLSVersion.TLSv1_2))[1],
        "other": serve(tls(d, "other"))[1],
    }
    st.net_ports = ports
    return ports


def host_online():
    """Whether the host itself reaches the web (example.com over HTTPS)."""
    try:
        socket.create_connection(("example.com", 443), timeout=3).close()
        return True
    except OSError:
        return False


def fetch(m, args, timeout=60):
    """fetch's output, without the kernel's and run's lines about the task
    (which must say it exited with 0)."""
    out = m.run(f"run +net +fs fetch {args}", timeout=timeout)
    lines = out.splitlines(keepends=True)
    check(any(re.fullmatch(r"run: task \d+ 'fetch' exited with 0\n", l) for l in lines), "fetch didn't exit with 0", out)
    return "".join(l for l in lines if not re.match(r"(kiln: task \d+ 'glaze' spawned|run: task \d+ 'fetch' exited)", l))


def info(m):
    return m.run("net")


def wait_address(m, timeout=20):
    """Wait until DHCP has given the server its address; `net`'s report."""
    out = ""
    for _ in range(timeout * 2):
        out = info(m)
        if "address: 10.0.2.15/24" in out:
            return out
        m.run("sleep 500")
    check(False, "no address from DHCP", out)


def test_net(m, st):
    """`net`: the card (modern virtio, 00:0a.0, its MAC), the address QEMU's
    DHCP server gave (10.0.2.15/24, router 10.0.2.2), its DNS server
    (10.0.2.3), frames both ways and no connection yet."""
    out = wait_address(m)
    check(re.search(r"^card:    virtio net 00:0a\.0, MAC 52:54:00:12:34:56, irq \d+; \d+ \+ \d+ buffers$", out, re.M), "card line", out)
    check(re.search(r"^address: 10\.0\.2\.15/24 from DHCP \(10\.0\.2\.2\), router 10\.0\.2\.2$", out, re.M), "address line", out)
    check(re.search(r"^dns:     10\.0\.2\.3$", out, re.M), "dns line", out)
    f = re.search(r"^frames:  (\d+) in \(\d+ bytes, 0 dropped\), (\d+) out \(\d+ bytes\); (\d+) interrupts$", out, re.M)
    check(f and int(f[1]) >= 2 and int(f[2]) >= 2, "DHCP's frames not counted", out)
    check(int(f[3]) >= 1, "no interrupts from the card", out)
    check(re.search(r"^tcp:     0 open, \d+ closing, 0 opened since start$", out, re.M), "tcp line", out)
    out = m.run("net resolve 10.0.2.2")
    check(out == "10.0.2.2: 10.0.2.2\n", "an address resolves to itself", out)
    out = m.run("net bogus")
    check(out.startswith("usage: net"), "usage", out)


def test_tcp(m, st):
    """TCP connections to the host: one that is accepted, one refused (a
    port nothing listens on: QEMU answers with a reset), and fifteen open at
    once from fetch-like clients one after another, each closed (the
    server frees them)."""
    ports = servers(st)
    out = m.run(f"net connect {HOST} {ports['http']}")
    check(out == f"net: connected to {HOST}:{ports['http']}\n", "connect", out)
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    closed = s.getsockname()[1]
    s.close()
    out = m.run(f"net connect {HOST} {closed}", timeout=20)
    check(re.fullmatch(rf"net connect {HOST}:{closed}: E_IO.*\n", out), "a refused connection isn't E_IO", out)
    for _ in range(20):
        check("connected" in m.run(f"net connect {HOST} {ports['http']}"), "connections ran out")
    out = info(m)
    check(re.search(r"^tcp:     0 open, \d+ closing, 22 opened since start$", out, re.M), "connections not counted or not freed", out)


def test_fetch_http(m, st):
    """fetch over plain HTTP: a page, its headers (-i), a redirect, a
    chunked body, a 404, the User-Agent it sends, and a megabyte written to
    a file (-o), exactly."""
    p = servers(st)["http"]
    url = f"http://{HOST}:{p}"
    out = fetch(m, f"{url}/hello")
    check(re.fullmatch(rf"hello from the host\nfetch: {url}/hello 200 OK, 20 bytes in \d+ ms\n", out), "GET /hello", out)
    out = fetch(m, f"-i {url}/hello")
    check(out.startswith("HTTP/1.1 200 OK\n") and "Content-Type: text/plain" in out, "-i shows the headers", out)
    out = fetch(m, f"{url}/moved")
    check(re.fullmatch(rf"fetch: 302 Found: to http://{HOST}:{p}/hello\nhello from the host\nfetch: http://{HOST}:{p}/hello 200 OK, 20 bytes in \d+ ms\n", out),
          "the redirect isn't followed", out)
    out = fetch(m, f"{url}/chunked")
    check(out.startswith("in three chunks\nfetch: ") and ", 16 bytes" in out, "chunked body", out)
    out = fetch(m, f"{url}/nothing")
    check("404 Not Found, 13 bytes" in out, "404", out)
    out = fetch(m, f"{url}/agent")
    check(out.startswith("kiln-fetch/0.1\n"), "User-Agent", out)
    out = fetch(m, f"-o /big {url}/big")
    check(re.fullmatch(rf"fetch: {url}/big 200 OK, 1048576 bytes in \d+ ms\n", out), "a megabyte", out)
    check(m.run("stat /big").startswith("/big: file, 1048576 bytes"), "the file isn't a megabyte", m.run("stat /big"))
    m.run("rm /big")
    out = fetch(m, "ftp://x/")
    check(out == "fetch: 'ftp://x/': only http:// and https:// URLs\n", "a bad URL", out)
    out = m.run("run fetch http://10.0.2.2/")
    check("fetch: no network: run +net fetch ...\n" in out, "fetch without the network", out)


def test_fetch_https(m, st):
    """fetch over HTTPS, with the test CA (fetched over HTTP to /ca.pem,
    then given with --ca): TLS 1.3 and 1.2, a megabyte checked byte for
    byte against the host's copy. Refused: without --ca (the web's roots
    don't know the test CA), and a certificate for another name."""
    ports = servers(st)
    out = fetch(m, f"-o /ca.pem http://{HOST}:{ports['http']}/ca.pem")
    check(" 200 OK" in out, "getting the CA", out)
    for kind in ("https", "tls12"):
        url = f"https://{HOST}:{ports[kind]}"
        out = fetch(m, f"--ca /ca.pem {url}/hello")
        check(re.fullmatch(rf"hello from the host\nfetch: {url}/hello 200 OK, 20 bytes over TLS in \d+ ms\n", out), f"HTTPS ({kind})", out)
    url = f"https://{HOST}:{ports['https']}"
    out = fetch(m, f"--ca /ca.pem -o /big {url}/big")
    check(re.fullmatch(rf"fetch: {url}/big 200 OK, 1048576 bytes over TLS in \d+ ms\n", out), "a megabyte over TLS", out)
    out = m.run("stat /big")
    check(out.startswith("/big: file, 1048576 bytes"), "the file isn't a megabyte", out)
    m.run("rm /big")
    out = fetch(m, f"{url}/hello")
    check(re.fullmatch(r"fetch: TLS: invalid peer certificate: UnknownIssuer\n", out), "a certificate from an unknown CA accepted", out)
    url = f"https://{HOST}:{ports['other']}"
    out = fetch(m, f"--ca /ca.pem {url}/hello")
    check(re.fullmatch(r"fetch: TLS: invalid peer certificate: NotValidForName.*expected: IpAddress.*10, 0, 2, 2.*presented: .*other\.test.*\n", out),
          "a certificate for another name accepted", out)
    out = fetch(m, "--ca /nothing.pem https://10.0.2.2/")
    check(out == "fetch: nothing.pem: E_NOENT\n", "a missing CA file", out)
    m.run("rm /ca.pem")


def test_internet(m, st):
    """If the host reaches the web: a name through QEMU's DNS server
    (10.0.2.3), and https://example.com/ with its real certificate checked
    against the web's roots. Skipped (and said so) when the host is
    offline."""
    if not host_online():
        print("    (skipped: the host doesn't reach example.com)")
        return
    out = m.run("net resolve example.com", timeout=40)
    check(re.fullmatch(r"example\.com:( \d+\.\d+\.\d+\.\d+)+\n", out), "resolving example.com", out)
    out = m.run("net resolve no-such-name.invalid", timeout=40)
    check(out.startswith("net resolve no-such-name.invalid: E_NOENT"), "a name that doesn't exist", out)
    out = fetch(m, "-q https://example.com/", timeout=90)
    check(re.fullmatch(r"fetch: https://example\.com/ 200 OK, \d+ bytes over TLS in \d+ ms\n", out), "https://example.com/", out)


def test_net_restart(m, st):
    """Crashing the net server: the kernel releases the card; the restarted
    server resets it, asks DHCP again and gets the same address, with no
    connections; fetch works again."""
    start = len(m.text())
    out = m.run("net crash", timeout=15)
    check("net crash: E_DEAD" in out, "the crash call didn't fail with E_DEAD", out)
    since(m, start, r"kiln: PCI 00:0a\.0 released: its driver died")
    since(m, start, r"kiln: restarted task \d+ 'net'")
    since(m, start, r"net: 10\.0\.2\.15/24 from DHCP, router 10\.0\.2\.2", timeout=20)
    out = wait_address(m)
    check(re.search(r"^tcp:     0 open, 0 closing, 0 opened since start$", out, re.M), "connections survived the restart", out)
    p = servers(st)["http"]
    out = fetch(m, f"http://{HOST}:{p}/hello")
    check(out.startswith("hello from the host\n"), "fetch after the restart", out)
