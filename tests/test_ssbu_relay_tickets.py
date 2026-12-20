#!/usr/bin/env python3
"""Tests for the lobby's signed-in mode (tools/ssbu_relay.py): lobby tickets, the online level and relay only.
Fake players on loopback, no game.

    python -I tests/test_ssbu_relay_tickets.py [-v]"""
import hashlib
import hmac
import os
import struct
import sys
import tempfile
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "tools"))
import ssbu_online_lobby as online   # noqa: E402
import ssbu_relay as R   # noqa: E402
from test_ssbu_relay import Player, Server   # noqa: E402
from test_ssbu_relay_su import SuPlayer   # noqa: E402
from test_ssbu_relay_v3 import NO_MODS, SIM, V3Player, mods, until   # noqa: E402

SECRET = b"a test secret, of these tests only"
ALICE, BOB = "00000000-0000-4000-8000-000000000001", "00000000-0000-4000-8000-000000000002"


def sign(body, secret=SECRET):
    return body + b"." + hmac.new(secret, body, hashlib.sha256).hexdigest().encode()


def ticket(uid=ALICE, name="Alice", seconds=600, secret=SECRET, more=""):
    """A ticket as OpenSmash's tools/dev/relay_pair.py signs them."""
    return sign(f"{uid}|{name}|{int(time.time()) + seconds}{more}".encode(), secret)


def blocks(tk, level):
    """A JOIN's end, as the game writes it (runtime/net_relay.c send_join)."""
    return ((b"TK" + struct.pack(">H", len(tk)) + tk if tk else b"") +
            (b"CV" + struct.pack(">H", level) if level is not None else b""))


class Game3(V3Player):
    """A game of protocol SN version 3 that signs in."""
    def __init__(self, server, tk=None, level=2, **kw):
        super().__init__(server, **kw)
        self.tk, self.level = tk, level

    def join_packet(self):
        return super().join_packet() + blocks(self.tk, self.level)


class Game2(Player):
    """The same of version 2."""
    def __init__(self, server, tk=None, level=2, mod_set=NO_MODS, **kw):
        super().__init__(server, **kw)
        self.tk, self.level, self.mod_set = tk, level, mod_set

    def join_packet(self, version=R.PROTOCOL, size=R.JOIN_SIZE):
        return super().join_packet(version, size) + b"WS" + struct.pack(">I", SIM) + self.mod_set + blocks(self.tk, self.level)


class CheckTicket(unittest.TestCase):
    def why(self, tk, **kw):
        who, why = R.check_ticket(SECRET, tk, **kw)
        self.assertIsNone(who)
        return why

    def test_good(self):
        self.assertEqual(R.check_ticket(SECRET, ticket()), ((ALICE, "Alice"), None))
        self.assertEqual(R.check_ticket(SECRET, ticket(more="|1700000000|later"))[0], (ALICE, "Alice"))
        self.assertEqual(R.check_ticket(SECRET, ticket(name="Mr. Zoé"))[0], (ALICE, "Mr. Zoé"))   # (a '.' in the name)

    def test_expired(self):
        self.assertEqual(self.why(ticket(seconds=-1)), R.OLD_TICKET)
        self.assertEqual(self.why(sign(b"a|b|100"), now=100), R.OLD_TICKET)
        self.assertIsNotNone(R.check_ticket(SECRET, sign(b"a|b|100"), now=99)[0])

    def test_not_signed_here(self):
        self.assertEqual(self.why(ticket(secret=b"another secret")), R.BAD_TICKET)
        good = ticket()
        for changed in (good.replace(b"Alice", b"Alicf"), good.replace(ALICE.encode(), BOB.encode()), good[:-1], good + b"0",
                        good.rpartition(b".")[0], good.rpartition(b".")[0] + b".", b".", b"x", b"\xff\xfe.\xff"):
            self.assertEqual(self.why(changed), R.BAD_TICKET, changed)

    def test_signed_but_not_a_ticket(self):
        for body in (b"", b"a|b", b"|b|99999999999", b"a||99999999999", b"a|b|", b"a|b|-1", b"a|b|1e9", b"a|b|99999999999999",
                     b"a b|b|99999999999", b"a|" + b"n" * 33 + b"|99999999999", b"a|\xff\xfe|99999999999", b"a|x\ny|99999999999",
                     b"a|   |99999999999", "a|b|٣٣٣٣٣٣".encode()):
            self.assertEqual(self.why(sign(body)), R.BAD_TICKET, body)

    def test_none(self):
        self.assertEqual(self.why(None), R.NO_TICKET)
        self.assertEqual(self.why(b""), R.NO_TICKET)

    def test_texts_fit_a_reject(self):
        for t in (R.NO_TICKET, R.BAD_TICKET, R.OLD_TICKET, R.ALREADY_ON, R.OLD_CLIENT):
            self.assertLessEqual(len(t.encode()), 63, t)

    def test_blocks(self):
        tk = ticket()
        self.assertEqual(R.join_blocks(blocks(tk, 2)), (tk, 2))
        self.assertEqual(R.join_blocks(blocks(None, 7)), (None, 7))
        self.assertEqual(R.join_blocks(b""), (None, 0))
        for n in range(len(blocks(tk, 2))):   # (cut short anywhere: never an error, never half a ticket)
            self.assertIn(R.join_blocks(blocks(tk, 2)[:n])[0], (None, tk))
        self.assertEqual(R.join_blocks(b"TK\xff\xff" + tk), (None, 0))
        self.assertEqual(R.join_blocks(b"ZZ\0\1x" + blocks(tk, 2)), (None, 0))

    def test_secret_file(self):
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "secret")
            with self.assertRaises(SystemExit):
                R.parse_args(["--ticket-secret-file", path])   # (missing: never a lobby open to all)
            for short in (b"", b"\n", b"short\n"):
                with open(path, "wb") as f:
                    f.write(short)
                with self.assertRaises(SystemExit):
                    R.parse_args(["--ticket-secret-file", path])
            with open(path, "wb") as f:
                f.write(SECRET + b"\r\n")
            o = R.parse_args(["--bind", "127.0.0.1", "--port", "5", "--relay-only", "--ticket-secret-file", path,
                              "--min-client-level", "1"])   # (OpenSmash's relay_pair.py starts it so)
            self.assertEqual((o.ticket_secret, o.relay_only, o.min_client_level), (SECRET, True, 1))
            o = online.parse_args(["--state", folder, "--ticket-secret-file", path])
            self.assertEqual(o.ticket_secret, SECRET)
        o = R.parse_args([])
        self.assertEqual((o.ticket_secret, o.relay_only, o.min_client_level), (None, False, 0))


class LobbyTest(unittest.TestCase):
    options = {}

    def setUp(self):
        self.server = Server(**self.options)
        self.lobby = self.server.lobby
        self.players = []

    def tearDown(self):
        for p in self.players:
            p.close()
        self.server.stop()

    def game(self, kind=Game3, **kw):
        p = kind(self.server, **kw)
        self.players.append(p)
        return p

    def refused(self, p, reason, why):
        """p's JOIN is refused so, in its own version, and leaves nothing behind."""
        before = len(self.lobby.by_addr)
        p.s.sendto(p.join_packet(), p.addr)
        r = p.first(R.REJECT)
        self.assertIsNotNone(r, "no REJECT")
        self.assertEqual((r[2], r[4:12], r[12], R.text(r[13:77])), (p.join_packet()[2], p.nonce, reason, why))
        self.assertIsNone(p.first(R.WELCOME, 0.1))
        self.assertEqual(len(self.lobby.by_addr), before)


class Tickets(LobbyTest):
    options = dict(ticket_secret=SECRET, su_port=0)

    def test_signed_in(self):
        for kind, uid in ((Game2, ALICE), (Game3, BOB)):
            p = self.game(kind, tk=ticket(uid, "Real"), name="Somebody else").join()
            c = self.lobby.by_ip[p.ip]
            self.assertEqual((c.account, c.name, c.verified), (uid, "Real", True))   # (the ticket's name, not the JOIN's)

    def test_after_mods(self):
        some = mods((b"a mod", 5), (b"another", 9))
        self.game(Game2, tk=ticket(ALICE), mod_set=some).join()
        self.game(Game3, tk=ticket(BOB), mod_set=some).join()

    def test_refused(self):
        for kind in (Game2, Game3):
            self.refused(self.game(kind), R.REJECT_TICKET, R.NO_TICKET)
            self.refused(self.game(kind, tk=ticket(seconds=-5)), R.REJECT_TICKET, R.OLD_TICKET)
            self.refused(self.game(kind, tk=ticket(secret=b"somebody else's secret")), R.REJECT_TICKET, R.BAD_TICKET)
        self.assertEqual(self.lobby.by_account, {})

    def test_older_games_are_refused(self):
        self.refused(self.game(Player), R.REJECT_TICKET, R.NO_TICKET)     # (no 'W' 'S': what the region check sends, too)
        self.refused(self.game(V3Player), R.REJECT_TICKET, R.NO_TICKET)

    def test_su_is_no_way_in(self):
        self.server.su_port = self.lobby.su.transport.get_extra_info("sockname")[1]
        p = self.game(SuPlayer)
        p.s.sendto(p.join_packet(), p.addr)
        r = p.first(R.SU_REJECT)
        self.assertIsNotNone(r)
        self.assertEqual(R.text(r[12:76]), R.NO_TICKET)
        self.assertEqual(len(self.lobby.by_addr), 0)

    def test_one_game_an_account(self):
        first = self.game(tk=ticket()).join()
        for kind in (Game2, Game3):
            self.refused(self.game(kind, tk=ticket()), R.REJECT_TICKET, R.ALREADY_ON)
        self.assertIs(self.lobby.by_account[ALICE], self.lobby.by_ip[first.ip])
        self.game(tk=ticket(BOB, "Bob")).join()   # (another account is no matter)
        first.leave()
        self.assertTrue(until(lambda: ALICE not in self.lobby.by_account))
        self.game(tk=ticket()).join()

    def test_a_restarted_game_takes_its_own_place(self):
        p = self.game(tk=ticket()).join()
        p.nonce = b"restart!"   # (a new game from the same address and port)
        p.join()
        self.assertEqual(len(self.lobby.by_addr), 1)

    def test_back_from_a_new_port(self):
        p = self.game(tk=ticket()).join()
        ip, moved = p.ip, self.game(tk=ticket())
        moved.nonce = p.nonce
        moved.join()
        self.assertEqual((moved.ip, len(self.lobby.by_addr)), (ip, 1))

    def test_another_account_never_takes_a_session(self):
        p = self.game(tk=ticket()).join()
        thief = self.game(tk=ticket(BOB, "Bob"))
        thief.nonce = p.nonce   # (even knowing the session's number)
        thief.join()
        self.assertNotEqual(thief.ip, p.ip)
        self.assertEqual(self.lobby.by_ip[p.ip].account, ALICE)

    def test_a_ticket_is_never_logged(self):
        said = []
        self.lobby.say = lambda *what: said.append(" ".join(map(str, what)))
        self.lobby.o.verbose = True
        good, bad = ticket(), ticket(secret=b"somebody else's secret")
        self.game(tk=good).join()
        self.refused(self.game(tk=bad), R.REJECT_TICKET, R.BAD_TICKET)
        self.assertTrue(said)
        for tk in (good, bad):
            self.assertNotIn(tk.rpartition(b".")[2].decode(), "\n".join(said))


class Level(LobbyTest):
    options = dict(min_client_level=2)

    def test_level(self):
        for kind in (Game2, Game3):
            self.game(kind, level=2).join()
            self.game(kind, level=3).join()
            self.refused(self.game(kind, level=1), R.REJECT_LEVEL, R.OLD_CLIENT)
            self.refused(self.game(kind, level=None), R.REJECT_LEVEL, R.OLD_CLIENT)


class OpenLobby(LobbyTest):
    def test_blocks_are_ignored(self):
        """A lobby that asks for no ticket lets in who has one, expired or not, as no account."""
        for kind in (Game2, Game3):
            for tk in (None, ticket(), ticket(seconds=-5)):
                p = self.game(kind, tk=tk, name="P").join()
                c = self.lobby.by_ip[p.ip]
                self.assertEqual((c.account, c.name), (None, "P"))


class RelayOnly(LobbyTest):
    """Two games that can connect directly, on a lobby that introduces players and on one that does not."""
    def played(self):
        a, b = (self.game(name=n, lan=(0x0A000001 + i, 40000 + i)).join() for i, n in enumerate("ab"))
        session = os.urandom(16)
        a.advertise(session)
        self.assertTrue(until(lambda: self.lobby.listings))
        b.ldn(a.ip, R.LM_JOIN, session)
        a.advertise(session, (b.ip,))
        self.assertTrue(until(lambda: self.lobby.network_of(self.lobby.by_ip[b.ip])))
        for _ in range(4):
            a.data(b.ip, b"hello")
            b.data(a.ip, b"hello")
            time.sleep(0.1)
        self.assertTrue(b.datas())   # (the game's traffic goes through either way)
        entries = [e for p in (a, b) for e in (p.peers(0.6) or (0, []))[1]]
        return a, entries

    def test_introduces_without_it(self):
        a, entries = self.played()
        self.assertTrue(a.flags & R.INTRODUCES)
        self.assertTrue(any(e[3] != (0, 0) and e[5] for e in entries), entries)

    def test_relay_only(self):
        self.lobby.o.relay_only = True
        a, entries = self.played()
        self.assertFalse(a.flags & R.INTRODUCES)
        self.assertTrue(a.flags & R.LOBBY)
        for _ip, _name, flags, public, lan, secret in entries:
            self.assertEqual((flags & 1, public, lan, secret), (0, (0, 0), (0, 0), 0))


class RelayOnlyPorts(LobbyTest):
    options = dict(relay_only=True, nat_port=0)

    def test_no_nat_port(self):
        self.assertEqual(self.lobby.nat_ports, {})


if __name__ == "__main__":
    unittest.main()
