#!/usr/bin/env python3
"""A small proxy for e2e-mac-settings.sh. It writes down where everyone wants to go, one line each.

e2e-proxy.py http|socks PORT LOG [NAME=HOST:PORT...]    The names are ones that only this proxy knows. One that
leads to `refuse` is refused."""
import re, socket, socketserver, sys, threading, urllib.parse

kind, port, log = sys.argv[1], int(sys.argv[2]), open(sys.argv[3], "a", buffering=1)
names = dict(a.split("=", 1) for a in sys.argv[4:])


def connect(host, port):
    if names.get(host) == "refuse":
        raise OSError("refused")
    to = names.get(host, f"{host}:{port}").rsplit(":", 1)
    return socket.create_connection((to[0], int(to[1])), 20)


def join(a, b):
    def copy(a, b):
        try:
            while data := a.recv(65536):
                b.sendall(data)
            b.shutdown(socket.SHUT_WR)
        except OSError:
            pass
    t = threading.Thread(target=copy, args=(a, b), daemon=True)
    t.start()
    copy(b, a)
    t.join()


def read_head(c):
    head = b""
    while not head.endswith(b"\r\n\r\n"):
        b = c.recv(1)
        if not b:
            return None
        head += b
    return head.decode("latin-1")


class Http(socketserver.BaseRequestHandler):
    def handle(self):
        c = self.request
        while head := read_head(c):
            method, target, _ = head.split("\r\n")[0].split(" ")
            log.write(f"{method} {target}\n")
            try:
                if method == "CONNECT":
                    host, port = target.rsplit(":", 1)
                    s = connect(host.strip("[]"), int(port))
                    c.sendall(b"HTTP/1.1 200 Connection established\r\nVia: e2e\r\n\r\n")
                    return join(c, s)
                url = urllib.parse.urlsplit(target)
                if url.scheme != "http":
                    c.sendall(b"HTTP/1.1 400 Not a URL\r\nContent-Length: 0\r\n\r\n")
                    continue
                s = connect(url.hostname, url.port or 80)
                path = url.path + ("?" + url.query if url.query else "")
                s.sendall(re.sub(r"^\S+ \S+", f"{method} {path or '/'}", head).encode("latin-1"))
                # Like most proxies it keeps the connection if it's told to. This one can't, so it's told not to.
                if not re.search(r"(?im)^connection: *close", head):
                    log.write("KEPT\n")
                return join(c, s)
            except OSError as e:
                c.sendall(f"HTTP/1.1 {'403 Forbidden by e2e' if str(e) == 'refused' else '504 No answer'}\r\nContent-Length: 0\r\n\r\n".encode())


class Socks(socketserver.BaseRequestHandler):
    def handle(self):
        c, exactly = self.request, lambda n: self.request.recv(n, socket.MSG_WAITALL)
        exactly(exactly(2)[1])
        c.sendall(b"\5\0")
        kind = exactly(4)[3]
        host = {1: lambda: socket.inet_ntoa(exactly(4)), 3: lambda: exactly(exactly(1)[0]).decode(), 4: lambda: socket.inet_ntop(socket.AF_INET6, exactly(16))}[kind]()
        port = int.from_bytes(exactly(2), "big")
        log.write(f"SOCKS {host}:{port}\n")
        try:
            s = connect(host, port)
        except OSError as e:
            return c.sendall(bytes([5, 2 if str(e) == "refused" else 4, 0, 1]) + bytes(6))
        c.sendall(b"\5\0\0\1" + bytes(6))
        join(c, s)


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = daemon_threads = True
    request_queue_size = 128


Server(("127.0.0.1", port), {"http": Http, "socks": Socks}[kind]).serve_forever()
