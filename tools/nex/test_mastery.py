"""Signed-in players on the game server: mastery points (nex/mastery.py), and players known by their account in the pages
(nex/board.py) and at the game server's login.   python -m nex.test_mastery   (from tools/; nex.selftest runs it too)"""
import hashlib
import hmac
import json
import sys
import tempfile
import time
import unittest

import ssbu_relay as relay

from . import mastery as M
from .matches import REPORT_EVERY, Matches
from .server import ACCOUNT, make_server

SECRET = b"a test secret, of these tests only"
DAY0 = 1_700_006_400.0   # (a UTC midnight)


def ticket(uid, name, seconds=600, secret=SECRET):
    body = f"{uid}|{name}|{int(time.time()) + seconds}".encode()
    return (body + b"." + hmac.new(secret, body, hashlib.sha256).hexdigest().encode()).decode("latin-1")


def result(me=0, end="normal", left=-1, start=3, a=("mario", 2, 1), b=("fox", 0, 2)):
    return {"v": 1, "me": me, "end": end, "left": left, "stock_start": start,
            "players": [{"slot": i, "fighter": f, "stocks": s, "place": p} for i, (f, s, p) in enumerate((a, b))]}


def report(n=1, mastery=None, **kw):
    """A report's data string, as runtime/net_results.c writes it."""
    d = {"id": f"{n:016x}", "mode": "quickplay", "players": 2, "seconds": 180, "ranked": False, "net": "rollback",
         "via": "lobby", "exact": True, "mastery": mastery or result()}
    d.update(kw)
    return json.dumps(d, separators=(",", ":"))


class Points(unittest.TestCase):
    def worth(self, **kw):
        _me, match = M.parse(result(**kw))
        return M.points(match, 0), M.points(match, 1)

    def test_formula(self):
        self.assertEqual(self.worth(), (120, 60))
        self.assertEqual(self.worth(start=5, a=("mario", 0, 2), b=("fox", 5, 1)), (50, 130))
        self.assertEqual(self.worth(start=5, a=("mario", 0, 2), b=("fox", 1, 1)), (70, 110))
        self.assertEqual(self.worth(end="time", start=0, a=("mario", 0, 1), b=("fox", 0, 2)), (100, 50))
        self.assertEqual(self.worth(end="time", a=("mario", 2, 0), b=("fox", 2, 0)), (50, 50))
        self.assertEqual(self.worth(end="left", left=1), (50, 0))

    def test_not_a_result(self):
        self.assertIsNotNone(M.parse(result()))
        bad = [None, [], "x", {}, result(me=2), result(me=-1), result(me=True), result(end="won"), result(left=1),
               result(end="left"), result(start=100), result(start=-1), result(a=("", 2, 1)), result(a=("MARIO", 2, 1)),
               result(a=("nobody", 2, 1)), result(a=("mario", -1, 1)), result(a=("mario", 2, 3)), result(a=(["mario"], 2, 1)),
               {**result(), "v": 2}, {**result(), "players": result()["players"][:1]}, {**result(), "players": [1, 2]},
               {**result(), "players": result()["players"][::-1]}]
        for m in bad:
            self.assertIsNone(M.parse(m), m)


class Counting(unittest.TestCase):
    def setUp(self):
        self.now = DAY0 + 3600
        self.m = M.Mastery(None, clock=lambda: self.now)

    def send(self, who, me, n=1, peer=None, **kw):
        data = Matches.parse(report(n, result(me=me, **kw.pop("result", {})), **kw))
        return self.m.report(who, who.title(), peer or "peer-" + who, data)

    def play(self, n, a="ann", b="bee", **kw):
        return self.send(a, 0, n, **kw), self.send(b, 1, n, **kw)

    def total(self, who):
        return self.m.me(who)["total"]

    def test_both_needed(self):
        self.assertEqual(self.send("ann", 0), "waiting")
        self.assertEqual(self.send("ann", 0), "waiting")
        self.assertEqual(self.total("ann"), 0)
        self.assertEqual(self.send("bee", 1), "counted")
        self.assertEqual((self.total("ann"), self.total("bee")), (120 + M.FIRST_WIN, 60))
        self.assertEqual(self.send("ann", 0), "already")
        self.assertEqual(self.send("eve", 0), "already")
        self.assertEqual((self.total("ann"), self.total("eve")), (170, 0))
        row = self.m.me("ann")["fighters"][0]
        self.assertEqual(row, {"fighter": "mario", "points": 170, "veteran": 0, "games": 1, "wins": 1, "last_at": int(self.now)})

    def test_they_must_agree(self):
        self.send("ann", 0)
        self.assertEqual(self.send("bee", 1, result={"a": ("mario", 0, 2), "b": ("fox", 2, 1)}), "differs")
        self.assertEqual(self.total("ann") + self.total("bee"), 0)
        self.assertEqual(self.send("eve", 1), "none")        # (a third account does not settle it)
        self.assertEqual(self.send("bee", 1), "counted")     # (its newest word agrees)

    def test_not_the_same_player(self):
        self.send("ann", 0)
        self.assertEqual(self.send("bee", 0), "differs")
        self.assertEqual(self.total("ann") + self.total("bee"), 0)

    def test_matches_that_do_not_count(self):
        for kw in ({"seconds": 59}, {"mode": "room"}, {"players": 3}):
            self.assertEqual(self.play(1, **kw), ("none", "none"), kw)
        self.assertEqual(self.play(1, seconds=60, mode="arena"), ("waiting", "counted"))

    def test_one_address(self):
        self.send("ann", 0, peer="192.0.2.1")
        self.assertEqual(self.send("bee", 1, peer="192.0.2.1"), "none")
        self.assertEqual(self.total("ann") + self.total("bee"), 0)

    def test_first_win_of_the_day(self):
        self.play(1)
        self.play(2)
        self.assertEqual(self.total("ann"), 170 + 120)
        self.play(3, result={"a": ("link", 2, 1)})
        self.assertEqual(self.total("ann"), 170 + 120 + 170)
        self.now += 86400
        self.play(4)
        self.assertEqual(self.total("ann"), 170 + 120 + 170 + 170)

    def test_pair_limit(self):
        for n in range(M.PAIR_A_DAY + 3):
            self.assertEqual(self.play(n)[1], "counted")
        self.assertEqual(self.total("bee"), 60 * M.PAIR_A_DAY)
        self.assertEqual(self.m.me("bee")["fighters"][0]["games"], M.PAIR_A_DAY + 3)
        self.play(100, b="cat")
        self.assertEqual(self.total("cat"), 60)
        self.now += 86400
        self.play(101)
        self.assertEqual(self.total("bee"), 60 * (M.PAIR_A_DAY + 1))

    def test_day_limit(self):
        for n in range(40):
            self.play(n, b=f"p{n}")
        self.assertEqual(self.total("ann"), M.DAY_POINTS)
        self.now += 86400
        self.play(99)
        self.assertEqual(self.total("ann"), M.DAY_POINTS + 170)

    def test_waits_only_so_long(self):
        self.send("ann", 0)
        self.now += M.WAIT + 1
        self.assertEqual(self.send("bee", 1), "waiting")

    def test_id_of_the_players(self):   # (not exact: the pair's next match has the same id)
        self.assertEqual(self.play(1, exact=False), ("waiting", "counted"))
        self.now += 200
        self.assertEqual(self.play(1, exact=False), ("waiting", "counted"))
        self.assertEqual(self.total("bee"), 120)

    def test_waiting_is_bounded(self):
        most, M.MAX_WAITING = M.MAX_WAITING, 10
        self.addCleanup(setattr, M, "MAX_WAITING", most)
        for n in range(50):
            self.send("ann", 0, n)
        self.assertLessEqual(len(self.m.waiting), 10)

    def test_kept(self):
        with tempfile.TemporaryDirectory() as d:
            self.m = M.Mastery(d, clock=lambda: self.now)
            self.play(1)
            self.m.flush(0.0, True)
            self.m = M.Mastery(d, clock=lambda: self.now)
            self.assertEqual(self.total("ann"), 170)
            self.assertEqual(self.send("ann", 0), "already")

    def test_board(self):
        self.play(1)
        self.play(2, a="cat", b="ann", result={"b": ("mario", 0, 2)})
        d = json.loads(self.m.top(0.0))
        self.assertEqual([(r["name"], r["points"]) for r in d["total"]], [("Ann", 230), ("Cat", 170), ("Bee", 60)])
        self.assertEqual([r["name"] for r in d["fighters"]["mario"]], ["Ann", "Cat"])
        self.assertEqual(d["total"][0]["id"], self.m.me("ann")["account"])
        self.assertNotIn("ann", self.m.top(0.0).decode())   # (no account id where anyone can read)


class Accounts(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.log = []
        self.nex = make_server(lambda *a: None, state_dir=self.dir.name, verbose=0, log=lambda *a: self.log.append(" ".join(map(str, a))))
        self.board = self.nex.board
        self.board.sign_in = lambda t: relay.check_ticket(SECRET, t.encode("latin-1", "replace"))[0]

    def http(self, method, path, tk=None, data=None, peer="192.0.2.1"):
        body = b"" if data is None else json.dumps({"player": "0" * 16, "t": 1, "sig": "0" * 64, "data": data}).encode()
        code, answer = self.board.http(method, path, {} if tk is None else {"x-opensmash-ticket": tk}, body, 1000.0, peer)
        return code, json.loads(answer)

    def test_a_match(self):
        ann, bee = ticket("id-ann", "Ann"), ticket("id-bee", "Bee")
        code, d = self.http("POST", "/match/played", ann, report(1, result(me=0)))
        self.assertEqual((code, d["mastery"]), (200, "waiting"))
        code, d = self.http("POST", "/match/played", bee, report(1, result(me=1)), peer="192.0.2.2")
        self.assertEqual((code, d["mastery"]), (200, "counted"))
        code, d = self.http("GET", "/mastery/me", ann)
        self.assertEqual((code, d["total"], d["fighters"][0]["fighter"]), (200, 170, "mario"))
        self.assertEqual([r["name"] for r in self.http("GET", "/mastery.json")[1]["total"]], ["Ann", "Bee"])
        self.assertEqual(self.http("POST", "/match/played", ann, report(2))[0], 429)   # (REPORT_EVERY)
        self.assertGreater(REPORT_EVERY, 0)
        self.assertFalse([line for line in self.log if ann in line or "id-ann" in line])

    def test_refused(self):
        for tk in (None, "", "x", ticket("id-ann", "Ann", -1), ticket("id-ann", "Ann", secret=b"other"), "\u20ac"):
            for method, path, data in (("GET", "/mastery/me", None), ("GET", "/gsp/me", None), ("POST", "/match/played", report())):
                self.assertEqual(self.http(method, path, tk, data)[0], 403, (tk, path))
        good = ticket("id-ann", "Ann")
        for method, path in (("GET", "/gsp/records"), ("POST", "/gsp/sync"), ("POST", "/gsp/profile"), ("POST", "/gsp/link")):
            self.assertEqual(self.http(method, path, good, "{}")[0], 403, path)
        self.assertEqual(self.http("POST", "/match/played", good, "{}")[0], 400)
        self.assertEqual(self.http("GET", "/gsp/me", good)[0], 404)

    def test_login_by_account(self):
        from . import selftest
        net = selftest.Net()
        net.server.account_at = {"10.13.0.2": ("id-ann", "Ann"), "10.13.0.3": ("id-ann", "Ann"), "10.13.0.4": ("id-bee", "Bee")}.get
        def login(ip, nsa):
            return selftest.authenticate(net, (ip, 49152), nsa, "Made up")[1]
        first = login("10.13.0.2", 0x1111)
        self.assertEqual(login("10.13.0.3", 0x2222), first)       # (the same account from another install)
        self.assertNotEqual(login("10.13.0.4", 0x1111), first)    # (another account from the first install)
        self.assertEqual(set(net.server.accounts.data["users"]), {ACCOUNT + "id-ann", ACCOUNT + "id-bee"})
        self.assertEqual(net.server.accounts.data["users"][ACCOUNT + "id-ann"]["name"], "Ann")
        self.assertEqual(net.server.board.profiles.of_pid[str(first)]["name"], "Ann")
        self.assertEqual(login("10.13.0.9", 0x3333) in (first, None), False)   # (no account there: by its install, as before)
        self.assertIn("0000000000003333", net.server.accounts.data["users"])


def run():
    result_ = unittest.TextTestRunner(verbosity=2).run(unittest.defaultTestLoader.loadTestsFromModule(sys.modules[__name__]))
    return 0 if result_.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(run())
