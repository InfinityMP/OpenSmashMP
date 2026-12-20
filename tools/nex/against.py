"""The Rust server's Online mode, tried from outside with the clients of nex.selftest over real sockets: two players join
the lobby, sign in on the game server, meet, find an arena by its ID, and talk through the relay.

    opensmashmp --ticket-secret-file FILE --bind 127.0.0.1 --port 39500 --db NEW_FILE
    python -m nex.against 39500 FILE        (from tools/)"""
import hashlib
import hmac
import socket
import struct
import sys
import time

from . import selftest
from .matchmaking import Session
from .prudp import CONNECT, F_ACK, F_NEED_ACK, LITE_PING, SYN, O_SIGNATURE, Packet, decode_lite, encode_lite, lite_size
from .selftest import login
from .server import ACCESS_KEY, SECURE_PORT
from .streams import StreamIn, StreamOut
from .test_arenas import found, text
from .test_hardening import call, u32s

HOST = "127.0.0.1"
BUILD = b"21450C647B8C5940ED5B68218EA128FD3C5D597D"
V2, JOIN, WELCOME, PING, PONG, DATA, LEAVE = 2, 1, 2, 4, 5, 6, 8
GATEWAY, NCS2 = 0x0A0D0001, 0x0A0DFFFE
O_LITE_SIGNATURE = 128
PIA = bytes.fromhex("32ab9864")


class Player:
    """A game in the lobby: its UDP socket."""

    def __init__(self, port, secret, name, code=b"smash"):
        self.port, self.name = port, name
        self.udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.udp.connect((HOST, port))
        body = f"id-{name}|{name}|{int(time.time()) + 600}".encode()
        ticket = body + b"." + hmac.new(secret, body, hashlib.sha256).hexdigest().encode()
        self.nonce = int.from_bytes(name.encode()[:8].ljust(8, b"\0"), "big")
        join = struct.pack(">2sBBQ32s32s40s2sIB", b"SN", V2, JOIN, self.nonce, code, name.encode(), BUILD, b"WS", 7, 0)
        self.udp.send(join + b"TK" + struct.pack(">H", len(ticket)) + ticket + b"CV" + struct.pack(">H", 2))
        w = self.wait(WELCOME)
        self.ip, self.cookie = struct.unpack(">IQ", w[12:24])
        self.ping()

    def ping(self):
        self.udp.send(struct.pack(">2sBBQQQH", b"SN", V2, PING, self.nonce, 1, self.cookie, 9))
        self.wait(PONG)

    def wait(self, kind, seconds=3.0):
        end = time.time() + seconds
        while time.time() < end:
            self.udp.settimeout(max(0.01, end - time.time()))
            try:
                p = self.udp.recv(2048)
            except socket.timeout:
                break
            if p[3] == kind:
                return p
        raise AssertionError(f"{self.name}: no message {kind}")

    def data(self, dst, sport, dport, body):
        self.udp.send(struct.pack(">2sBBIIHH", b"SN", V2, DATA, self.ip, dst, sport, dport) + body)

    def leave(self):
        self.udp.send(struct.pack(">2sBBQ", b"SN", V2, LEAVE, self.nonce))


class Net:
    """What nex.selftest's clients call the server by, each stream a TCP connection."""

    def __init__(self, port):
        self.port, self.boxes, self.server, self.socks, self.parts, self.signed = port, {}, self, {}, {}, {}

    def stream_open(self, addr, port, _write):
        s = socket.create_connection((HOST, self.port))
        ip = struct.unpack(">I", socket.inet_aton(addr[0]))[0]
        s.sendall(b"SSBUNEX1" + struct.pack(">IHH", ip, addr[1], port))
        self.socks[(addr, port)], self.parts[(addr, port)] = s, b""

    def stream_packet(self, addr, port, data, _now):
        # (as the game sends it: to the port the sign-in named, and a CONNECT signed)
        p = decode_lite(data)
        p.dst = 2 if port == SECURE_PORT else 1
        if p.type == CONNECT:
            key = hashlib.md5(ACCESS_KEY.encode()).digest()
            p.options[O_LITE_SIGNATURE] = hmac.new(key, key + self.signed[(addr, port)], hashlib.md5).digest()
        self.socks[(addr, port)].sendall(encode_lite(p))
        self.read(addr, port)

    def read(self, addr, port, seconds=0.15):
        """What comes until nothing has for a while."""
        key = (addr, port)
        s = self.socks[key]
        s.settimeout(seconds)
        while True:
            try:
                got = s.recv(65536)
            except socket.timeout:
                return True
            except ConnectionError:
                return False
            if not got:
                return False
            buf = self.parts[key] + got
            while (n := lite_size(buf)) and n <= len(buf):
                assert n > 0, buf[:16].hex()
                self.boxes.setdefault(addr, []).append(buf[:n])
                p = decode_lite(buf[:n])
                if p.type == SYN:
                    self.signed[key] = p.options[O_SIGNATURE]
                buf = buf[n:]
            self.parts[key] = buf


def ok(m):
    assert m.success, m
    return StreamIn(m.body)


def room(o, max_participants):
    """The room a player asks for, as the game writes it: what both its search and its arena start with."""
    ms = Session()
    ms.min_participants, ms.max_participants = 2, max_participants
    ms.game_mode, ms.attribs, ms.app_buffer = 3, [1, 0, 0, 0, 0, 0], b"rules"
    ms.encode(o, 0)
    o.list([], StreamOut.pid)
    o.u32(0)
    o.u32(0)
    o.string("")
    o.u16(1)


def auto_matchmake(c):
    """AutoMatchmakeWithParam as the game sends it, for a match of two."""
    def wanted(q):
        q.list([""] * 6, StreamOut.string)
        for number in ("3", "", "", ""):
            q.string(number)
        q.bool(True)    # vacant only
        q.bool(True)    # not the locked ones
        q.bool(False)
        q.u32(0)
        q.u16(1)
        q.struct(lambda m: m.u32(0))
        q.bool(True)
        q.bool(True)
        q.u32(0)
        q.string("")

    def p(o):
        room(o, 2)
        o.u32(1)
        o.struct(wanted)
        o.list([], StreamOut.u32)
    out = StreamOut()
    out.struct(p)
    return Session.parse(ok(call(c, 109, 40, out.get())))


def join_param(gid):
    out = StreamOut()

    def p(o):
        o.u32(gid)
        o.list([], StreamOut.pid)
        o.u32(0)
        o.u32(0)
        o.u8(0)
        for _ in range(3):   # the password, the system's, the message
            o.string("")
        o.u16(1)
    out.struct(p)
    return out.get()


def stations(c, gid):
    return c.rpc(21, 41, u32s(gid)).list(StreamIn.string)


def main(port, secret_file):
    with open(secret_file, "rb") as f:
        secret = f.read().rstrip(b"\r\n")
    selftest.LITE = True
    net = Net(port)
    ann, bee, eve = Player(port, secret, "Ann"), Player(port, secret, "Bee"), Player(port, secret, "Eve", b"another code")

    # the NAT check, at both addresses
    for kind, to, asked, answers in [(101, GATEWAY, 10025, 10025), (102, GATEWAY, 10025, 10125), (103, NCS2, 10025, 10025)]:
        ann.data(to, 5000, asked, struct.pack(">IIII", kind, 0, 0, 0))
        p = ann.wait(DATA)
        assert struct.unpack(">IIHH", p[4:16]) == (to, ann.ip, answers, 5000), p.hex()
        assert struct.unpack(">IIII", p[16:32]) == (kind, 5000, ann.ip, 0), p.hex()
    print("NAT check ok")

    def online(p, nsa):
        return login(net, (socket.inet_ntoa(struct.pack(">I", p.ip)), 1), nsa, p.name)
    a, b, e = online(ann, 1), online(bee, 2), online(eve, 3)
    assert len({a.pid, b.pid, e.pid}) == 3
    first = a.pid

    # Quickplay: those of one lobby code meet, and nobody else
    ann.data(bee.ip, 7000, 7001, PIA + b"early")
    ga, gb, ge = auto_matchmake(a), auto_matchmake(b), auto_matchmake(e)
    assert ga.gid == gb.gid != ge.gid and gb.owner == a.pid, (ga.gid, gb.gid, ge.gid)
    net.read(a.addr, a.port)
    a.collect()
    assert any(m.request and (m.protocol, m.method) == (14, 1) for m in a.received), "the owner was not told"
    print("met; the owner was told")

    ann.data(GATEWAY, 55170, 33335, PIA + bytes(12))
    ann.ping()
    urls = stations(b, ga.gid)
    print("stations", urls)
    plays_on = all(";port=55170;" in u for u in urls)

    # the relay carries the two players' packets, and only theirs
    for src, dst in [(ann, bee), (bee, ann)]:
        src.data(dst.ip, 55170, 50107, PIA + b"game")
        p = dst.wait(DATA)
        assert struct.unpack(">IIHH", p[4:16]) == (src.ip, dst.ip, 55170, 50107) and p[16:] == PIA + b"game", p
    eve.data(bee.ip, 7000, 7001, PIA + b"nosy")
    bee.udp.settimeout(0.5)
    try:
        raise AssertionError(f"Bee got {bee.udp.recv(2048).hex()}")
    except socket.timeout:
        pass
    print("relay ok")
    for c, g in [(b, gb), (a, ga), (e, ge)]:   # (the owner last: the room goes with it)
        ok(call(c, 50, 1, u32s(g.gid) + text("")))

    # an arena, found by its ID; another lobby code does not see it
    arena = StreamOut()
    arena.struct(lambda o: room(o, 3))
    gid = Session.parse(ok(call(a, 109, 38, arena.get()))).gid
    code = StreamIn(ok(call(a, 109, 55, u32s(gid))).struct()[1]).string()
    assert len(code) == 5 and not set(code) & set("01IOZ"), code
    wrapped = text(code) + bytes(8)
    by_code = b"\0" + len(wrapped).to_bytes(4, "little") + wrapped
    assert ok(call(b, 109, 56, by_code)).u32() == gid
    assert not call(e, 109, 56, by_code).success
    assert found(call(b, 109, 48, u32s(1, gid))) == [gid]
    ok(call(b, 109, 39, join_param(gid)))
    assert not call(e, 109, 39, join_param(gid)).success
    print("arena ok, ID", code)

    # what only Smash asks
    power = bytes.fromhex("001900000007b40500007b000000b4050000000000000000000001000000")
    ok(call(a, 115, 82, power))
    assert call(a, 115, 84).body[:5 + len(power)] == u32s(1) + b"\x07" + power
    assert call(b, 115, 84).body[:4] == u32s(0)
    ok(call(b, 115, 38, bytes(52) + b"\2" + bytes(972)))
    assert ok(call(a, 109, 58, u32s(1))).u32() == 0
    print("records ok")

    # nobody's stream, and the streams of one who left the lobby
    for ip, vport in [(0x0A0D0909, 60000), (ann.ip, 1234)]:
        s = socket.create_connection((HOST, port))
        s.sendall(b"SSBUNEX1" + struct.pack(">IHH", ip, 1, vport) + b"\x80")
        s.settimeout(8)
        try:
            assert s.recv(1) == b"", "served"
        except ConnectionError:
            pass
    ann.leave()
    time.sleep(0.5)
    assert not net.read(a.addr, a.port, 3), "still served"
    net.read(b.addr, b.port)
    b.collect()
    assert any(m.request and m.protocol == 14 for m in b.received), "the arena was not told"
    again = Player(port, secret, "Ann")
    a = online(again, 1)
    assert a.pid == first, "another pid"
    print("leaving ok")

    # the game's keep-alive over a stream, of a type of its own
    acks = [(p.type, p.flags & F_ACK) for p in a.send(Packet(LITE_PING, F_NEED_ACK, seq=1), b"", b"")]
    wrong = [what for what, right in [
        ("the stations do not say the port the game plays on", plays_on),
        ("the game's keep-alive is not answered", acks == [(LITE_PING, F_ACK)]),
    ] if not right]
    print(*(f"NOT OK: {what}" for what in wrong) if wrong else ["ok"], sep="\n")
    return bool(wrong)


if __name__ == "__main__":
    sys.exit(main(int(sys.argv[1]), sys.argv[2]))
