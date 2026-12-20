"""Mastery points: what an account earned with each fighter, on a server for signed-in players (lobby tickets).

The game says how a match ended (the "mastery" object of POST /match/played, OpenSmash's runtime/net_results.c) and never
a number of points: they are worked out here. The rules are OpenSmash's, as its runtime/mastery_tag.h and
net_mastery_tag.c give them, so that the points the game shows after a match are the ones counted here:

  - a match of 2 players in Quickplay or a Battle Arena, MIN_SECONDS or longer;
  - PLAYED for playing it and WON more for the winner, who gets STOCK more for each stock left (WINNER_STOCKS at
    most); the loser gets STOCK for each stock taken (LOSER_STOCKS at most; a time match has no stocks);
  - a match a player left: nothing for that player, PLAYED for the other;
  - FIRST_WIN more for an account's first win of the day (UTC) with a fighter;
  - nothing past PAIR_A_DAY matches a day of the same two accounts, DAY_POINTS points a day at most, and nothing
    between two players at one internet address.

Both games have to report the match, each signed in with its own account, and to agree on it. One report alone gives
nothing to anyone: nobody else can confirm it. So the player whose opponent pulled the plug gets nothing either."""
import hashlib
import json
import os
import time

from .matches import Matches, day_of
from .server import JsonStore

PLAYED, WON, STOCK = 50, 50, 10
WINNER_STOCKS, LOSER_STOCKS = 30, 20
FIRST_WIN = 50
MIN_SECONDS = 60
PAIR_A_DAY = 5
DAY_POINTS = 2000
MODES = ("quickplay", "arena")
WAIT = 900.0             # seconds a report waits for the other player's
WAIT_INEXACT = 60.0      # the same when the match's id is its players' (their next match has it too)
PAID_KEEP = 2 * 86400    # seconds a match that gave points is remembered
MAX_WAITING = 20000      # reports waiting for the other, at most
MAX_ACCOUNTS = 200000
MAX_TOTAL, MAX_OF_FIGHTER = 1000, 100   # accounts /mastery.json lists, in all and of each fighter
BOARD_EVERY = 30.0       # seconds /mastery.json is kept before it is made again
REGION = "infinity"
# The fighters a report may name: OpenSmash's keys (runtime/net_discord_core.c, KEYS and PARTS).
FIGHTERS = frozenset("""
mario donkey link samus samusd yoshi kirby fox pikachu luigi ness captain purin peach daisy koopa ice_climber sheik zelda
mariod pichu falco marth lucina younglink ganon mewtwo roy chrom gamewatch metaknight pit pitb szerosuit wario snake ike
ptrainer diddy lucas sonic dedede pikmin lucario robot toonlink wolf murabito rockman wiifit rosetta littlemac gekkouga
palutena pacman reflet shulk koopajr duckhunt ryu ken cloud kamui bayonetta richter inkling ridley krool simon shizue
gaogaen miifighter miiswordsman miigunner packun jack brave buddy dolly master tantan pickel edge element demon trail
popo nana pzenigame pfushigisou plizardon ptrainer_low eflame elight eflame_first eflame_only elight_first elight_only
flame_first light_first""".split())


def public_id(account):
    """What an account is called where anyone can read it."""
    return hashlib.sha256(("opensmash-account\n" + account).encode()).hexdigest()[:16]


def parse(m):
    """A report's "mastery" object as (this game's slot, what both games must agree on), or None when it is not one
    that can give points. What they agree on: (end, the slot of who left, stocks at the start, ((fighter, stocks
    left, place) of each slot))."""
    def number(v, low, high):
        return type(v) is int and low <= v <= high
    if not isinstance(m, dict) or type(m.get("v")) is not int or m["v"] != 1 or m.get("end") not in ("normal", "time", "left"):
        return None
    players = m.get("players")
    if not isinstance(players, list) or len(players) != 2:
        return None
    if not number(m.get("me"), 0, 1) or not number(m.get("left"), -1, 1) or not number(m.get("stock_start"), 0, 99):
        return None
    if (m["end"] == "left") != (m["left"] >= 0):   # (a fight cut off, with nobody named, says nothing of anyone)
        return None
    rows = []
    for slot, p in enumerate(players):
        if (not isinstance(p, dict) or not number(p.get("slot"), slot, slot) or not isinstance(p.get("fighter"), str)
                or p["fighter"] not in FIGHTERS or not number(p.get("stocks"), 0, 99) or not number(p.get("place"), 0, 2)):
            return None
        rows.append((p["fighter"], p["stocks"], p["place"]))
    return m["me"], (m["end"], m["left"], m["stock_start"], tuple(rows))


def winner(match):
    """The winner's slot, or None (a tie, a match somebody left, a time match's places)."""
    end, _left, _start, rows = match
    places = [place for _f, _s, place in rows]
    return None if end == "left" or sorted(places) != [1, 2] else places.index(1)


def points(match, slot):
    """What the match is worth to the player in slot, before the day's bonus and limits."""
    end, left, start, rows = match
    if end == "left":
        return 0 if left == slot else PLAYED
    won = winner(match)
    if won is None:
        return PLAYED
    kept = min(rows[won][1], start)
    if won == slot:
        return PLAYED + WON + min(WINNER_STOCKS, STOCK * kept)
    return PLAYED + min(LOSER_STOCKS, STOCK * (start - kept))


class Mastery(JsonStore):
    """account id -> {"name", "fighters": {fighter: {"points", "games", "wins", "last_at"}}, "day", and of that day:
    "day_points", "day_wins" (fighters), "day_pairs" ({account id: matches})}; and the matches that gave points."""

    def __init__(self, state_dir, clock=time.time):
        super().__init__(os.path.join(state_dir, "nex_mastery.json") if state_dir else None)
        self.clock = clock
        self.data = {"accounts": {}, "paid": {}}
        loaded = self.load()
        if isinstance(loaded, dict):
            self.data.update(loaded)
        self.waiting = {}    # match id -> {"at", "by": {account id: (address, slot, match, seconds)}}
        self.board = None    # (when, /mastery.json)

    def content(self):
        return self.data

    # ---- reports --------------------------------------------------------------------------------
    def report(self, account, name, peer, data):
        """A report (data: Matches.parse's) of the signed-in account at address peer. What became of it, for the
        answer: "none" (it can give no points), "waiting" (for the other player's), "differs", "already", or
        "counted"."""
        got = parse(data.get("mastery"))
        if got is None or data["mode"] not in MODES or data["players"] != 2 or data["seconds"] < MIN_SECONDS:
            return "none"
        slot, match = got
        now = self.clock()
        key = ("x" if data["exact"] else "w") + data["id"]
        if key in self.data["paid"] and data["exact"]:
            return "already"
        wait = WAIT if data["exact"] else WAIT_INEXACT
        e = self.waiting.get(key)
        if e is None or now - e["at"] > wait:
            self.make_room(now)
            e = self.waiting[key] = {"at": now, "by": {}}
        if account not in e["by"] and len(e["by"]) >= 2:
            return "none"    # (a third account in a match of two)
        e["by"][account] = (peer, slot, match, name)   # (again from the same one: its newest word)
        if len(e["by"]) < 2:
            return "waiting"
        (a, (peer_a, slot_a, match_a, name_a)), (b, (peer_b, slot_b, match_b, name_b)) = e["by"].items()
        if match_a != match_b or slot_a == slot_b:
            return "differs"
        del self.waiting[key]
        self.data["paid"][key] = now
        self.dirty = True
        if peer_a and peer_a == peer_b:
            return "none"
        sides = [self.account(a, name_a, now), self.account(b, name_b, now)]
        if None in sides:
            return "none"
        played = sides[0]["day_pairs"].get(b, 0)   # (the same number on both sides)
        sides[0]["day_pairs"][b] = sides[1]["day_pairs"][a] = played + 1
        for mine, its_slot in zip(sides, (slot_a, slot_b)):
            self.give(mine, its_slot, match, played < PAIR_A_DAY, now)
        self.board = None
        return "counted"

    def make_room(self, now):
        if len(self.waiting) >= MAX_WAITING:
            self.waiting = {k: e for k, e in self.waiting.items() if now - e["at"] <= WAIT}
            while len(self.waiting) >= MAX_WAITING:
                self.waiting.pop(next(iter(self.waiting)))
        paid = self.data["paid"]
        if len(paid) > 1000 and now - next(iter(paid.values())) > PAID_KEEP:   # (oldest first)
            self.data["paid"] = {k: t for k, t in paid.items() if now - t <= PAID_KEEP}

    def account(self, account, name, now):
        """An account's entry, with today's counts; None when no more can be kept."""
        accounts, day = self.data["accounts"], day_of(now)
        mine = accounts.get(account)
        if mine is None:
            if len(accounts) >= MAX_ACCOUNTS:
                return None
            mine = accounts[account] = {"fighters": {}}
        if mine.get("day") != day:
            mine.update(day=day, day_points=0, day_wins=[], day_pairs={})
        mine["name"] = name
        return mine

    @staticmethod
    def give(mine, slot, match, paid, now):
        """The match in slot's own account: a game, perhaps a win, and its points when it is one that pays."""
        fighter, won = match[3][slot][0], winner(match) == slot
        f = mine["fighters"].setdefault(fighter, {"points": 0, "games": 0, "wins": 0, "last_at": 0})
        f["games"] += 1
        f["wins"] += won
        f["last_at"] = int(now)
        if not paid:
            return
        n = points(match, slot)
        if won and fighter not in mine["day_wins"]:
            mine["day_wins"].append(fighter)
            n += FIRST_WIN
        n = min(n, DAY_POINTS - mine["day_points"])
        mine["day_points"] += n
        f["points"] += n

    # ---- what is shown --------------------------------------------------------------------------
    def me(self, account):
        """GET /mastery/me ("veteran": OpenSmash's bonus for its older records; there is none here)."""
        fighters = self.data["accounts"].get(account, {}).get("fighters", {})
        rows = [{"fighter": k, "points": f["points"], "veteran": 0, "games": f["games"], "wins": f["wins"], "last_at": f["last_at"]}
                for k, f in sorted(fighters.items(), key=lambda r: (-r[1]["points"], r[0]))]
        return {"region": REGION, "account": public_id(account), "total": sum(r["points"] for r in rows), "fighters": rows}

    def top(self, now):
        """GET /mastery.json, as bytes: the accounts with the most points, in all and with each fighter."""
        if self.board is not None and now - self.board[0] < BOARD_EVERY:
            return self.board[1]
        total, of = [], {}
        for account, mine in self.data["accounts"].items():
            row = {"id": public_id(account), "name": mine["name"], "veteran": 0}
            n = 0
            for k, f in mine["fighters"].items():
                if f["points"] > 0:
                    n += f["points"]
                    of.setdefault(k, []).append({**row, "points": f["points"]})
            if n > 0:
                total.append({**row, "points": n})

        def best(rows, most):
            return sorted(rows, key=lambda r: (-r["points"], r["id"]))[:most]
        body = json.dumps({"region": REGION, "updated": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(self.clock())),
                           "fighters": {k: best(rows, MAX_OF_FIGHTER) for k, rows in sorted(of.items())},
                           "total": best(total, MAX_TOTAL)}, separators=(",", ":")).encode()
        self.board = (now, body)
        return body


def read_report(body):
    """(the data string, Matches.parse's of it) of a POST /match/played body; (None, None) when it is not one."""
    try:
        d = json.loads(body.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return None, None
    data = d.get("data") if isinstance(d, dict) else None
    return (data, Matches.parse(data)) if isinstance(data, str) else (None, None)
